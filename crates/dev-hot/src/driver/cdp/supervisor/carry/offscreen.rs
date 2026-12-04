//! The extension's offscreen document, which a reload closes. What the background passed to
//! `offscreen.createDocument` is kept by its hooks (`worker_hooks`); of a document made before
//! them, the browser tells the address alone.

use serde::{Deserialize, Serialize};

use crate::driver::cdp::supervisor::wire::protocol::Evaluate;
use crate::driver::cdp::supervisor::Shared;
use crate::error::Result;

/// The open document as it can be made again, or null. Its reasons are told by no API, so one
/// the hooks didn't see made takes a reason that puts no time limit on it.
const DESCRIBE: &str = r#"(async () => {
  const open = await chrome.runtime.getContexts?.({ contextTypes: ["OFFSCREEN_DOCUMENT"] });
  if (!open?.length) return null;
  const [{ documentUrl: url }] = open;
  const made = globalThis.__devOffscreen;
  const isSame = made && new URL(made.url, chrome.runtime.getURL("")).href === url;
  return isSame ? made : { url, reasons: ["DOM_PARSER"], justification: "Open before a reload" };
})()"#;

/// Makes the document again, unless the reloaded background does so itself: it gets a moment to,
/// since an extension may only have one.
const MAKE: &str = r#"(async details => {
  if (!chrome.offscreen) return false;
  await new Promise(resolve => setTimeout(resolve, 1000));
  const open = await chrome.runtime.getContexts({ contextTypes: ["OFFSCREEN_DOCUMENT"] });
  if (open.length) return false;
  await chrome.offscreen.createDocument(details);
  return true;
})"#;

/// The parameters of `offscreen.createDocument`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct OffscreenDocument {
    url: String,
    reasons: Vec<String>,
    justification: String,
}

/// The document open now, asked in the background at `worker`.
pub(super) async fn describe(shared: &Shared, worker: &str) -> Result<Option<OffscreenDocument>> {
    let described = shared.evaluate(worker, &Evaluate::new(DESCRIBE)).await?;
    Ok(serde_json::from_value(described)?)
}

/// Makes the `saved` document again from the reloaded background at `worker`.
pub(super) async fn make(shared: &Shared, worker: &str, saved: &OffscreenDocument) -> Result<()> {
    let expression = format!("{MAKE}({})", serde_json::to_string(saved)?);
    let made = shared.evaluate(worker, &Evaluate::new(&expression)).await?;
    let is_made: bool = serde_json::from_value(made)?;
    if is_made {
        tracing::info!("Made {} again", saved.url);
    }
    Ok(())
}
