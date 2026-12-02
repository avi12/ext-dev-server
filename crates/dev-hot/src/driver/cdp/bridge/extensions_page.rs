//! The browser's extensions page, the one place that knows which folder each unpacked extension
//! was loaded from and can reload one without the debugging pipe.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::sleep;

use crate::driver::cdp::bridge::upstream::Upstream;
use crate::driver::cdp::{LoadRequest, PipeCommand};
use crate::error::{Error, Result};

/// Edge shows its own page for it.
const EXTENSIONS_URL: &str = "chrome://extensions/";
const READY_EXPRESSION: &str = "Boolean(globalThis.chrome?.developerPrivate)";
const READY_ATTEMPTS: u32 = 100;
const READY_INTERVAL: Duration = Duration::from_millis(100);
/// The id of the unpacked extension loaded from `directory`, or nothing.
const FIND_FUNCTION: &str = r"async directory => {
  const fold = path => path?.replaceAll('\\', '/').replace(/\/$/, '').toLowerCase();
  const infos = await chrome.developerPrivate.getExtensionsInfo();
  return infos.find(info => fold(info.path) === fold(directory))?.id ?? null;
}";
/// Resolves once `find` answers an id, asking again only when an extension changes.
const WAIT_FUNCTION: &str = r"(find, directory) => new Promise(resolve => {
  const check = async () => {
    const id = await find(directory);
    if (id) { chrome.developerPrivate.onItemStateChanged.removeListener(check); resolve(id); }
  };
  chrome.developerPrivate.onItemStateChanged.addListener(check);
  check();
})";

/// An extensions page the dev server opened, to be closed again.
struct Page<'upstream> {
    upstream: &'upstream Upstream,
    target: String,
    session: String,
}

impl<'upstream> Page<'upstream> {
    async fn open(upstream: &'upstream Upstream) -> Result<Self> {
        let parameters = json!({ "url": EXTENSIONS_URL, "background": true });
        let created = upstream
            .call(None, "Target.createTarget", parameters)
            .await?;
        let target = created
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Protocol("the browser opened no page".to_owned()))?
            .to_owned();
        let parameters = json!({ "targetId": &target, "flatten": true });
        let session = upstream.attach("Target.attachToTarget", parameters).await?;
        let page = Self {
            upstream,
            target,
            session,
        };
        for _ in 0..READY_ATTEMPTS {
            // The page may still be navigating, which fails the evaluation
            let is_ready = page.evaluate(READY_EXPRESSION).await;
            if is_ready.is_ok_and(|value| value == Value::Bool(true)) {
                return Ok(page);
            }
            sleep(READY_INTERVAL).await;
        }
        page.close().await;
        Err(Error::Timeout("the browser's extensions page"))
    }

    async fn evaluate(&self, expression: &str) -> Result<Value> {
        let parameters = json!({
            "expression": expression,
            "awaitPromise": true,
            "returnByValue": true,
        });
        let mut reply = self
            .upstream
            .call(Some(&self.session), "Runtime.evaluate", parameters)
            .await?;
        if let Some(details) = reply.get("exceptionDetails") {
            return Err(Error::Protocol(format!("evaluation threw: {details}")));
        }
        Ok(reply
            .pointer_mut("/result/value")
            .map_or_default(Value::take))
    }

    async fn close(self) {
        let parameters = json!({ "targetId": self.target });
        let closed = self
            .upstream
            .call(None, "Target.closeTarget", parameters)
            .await;
        if let Err(error) = closed {
            tracing::debug!("the extensions page was not closed: {error}");
        }
    }
}

pub(super) async fn unpacked_extension(
    upstream: &Upstream,
    directory: &Path,
    when_missing: impl FnOnce(),
) -> Result<String> {
    let directory = serde_json::to_string(directory)?;
    let page = Page::open(upstream).await?;
    let mut found = page
        .evaluate(&format!("({FIND_FUNCTION})({directory})"))
        .await?;
    if found.is_null() {
        let parameters = json!({ "targetId": &page.target });
        upstream
            .call(None, "Target.activateTarget", parameters)
            .await?;
        when_missing();
        let waiting = format!("({WAIT_FUNCTION})({FIND_FUNCTION}, {directory})");
        found = page.evaluate(&waiting).await?;
    }
    page.close().await;
    found
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Protocol("the extensions page named no extension".to_owned()))
}

async fn reload(upstream: &Upstream, id: &str) -> Result<()> {
    let quoted = serde_json::to_string(id)?;
    let page = Page::open(upstream).await?;
    let expression = format!(
        "chrome.developerPrivate.reload({quoted}, {{ failQuietly: true }}).then(() => true)"
    );
    let outcome = page.evaluate(&expression).await;
    page.close().await;
    outcome.map(drop)
}

/// Answers an [`crate::driver::cdp::ExtensionLoader`]'s requests for the extension `id`.
pub(super) async fn serve_loads(
    upstream: Arc<Upstream>,
    id: String,
    mut requests: mpsc::Receiver<LoadRequest>,
) {
    while let Some(LoadRequest { command, answer }) = requests.recv().await {
        let outcome = match command {
            PipeCommand::Load(None) => reload(&upstream, &id)
                .await
                .map(|()| id.clone())
                .map_err(|error| error.to_string()),
            PipeCommand::Load(Some(_)) | PipeCommand::Uninstall(_) => {
                Err("a browser the dev server didn't launch takes no other extension".to_owned())
            }
        };
        answer.send(outcome).ok();
    }
}
