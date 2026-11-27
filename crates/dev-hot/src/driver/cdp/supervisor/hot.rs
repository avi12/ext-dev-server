//! Serves the hot pages' bundles in place of their built entry scripts. Every document is asked to
//! hold the extension's own script requests (`Fetch` with one URL pattern, so the page's other
//! traffic is never touched); a held request for a hot page's entry script is answered with the
//! bundle, from the extension's own origin, so its `script-src 'self'` lets it run, and every other
//! one continues untouched. Nothing is written to the build output.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::time::timeout;

use crate::driver::cdp::supervisor::Shared;
use crate::pages::hot::ServedScripts;

/// How long a page that opens while the first bundles are made waits for them.
const BUNDLE_WAIT: Duration = Duration::from_secs(30);
const SCRIPT_RESOURCE: &str = "Script";
const JAVASCRIPT_TYPE: &str = "text/javascript";
/// A bundle kept in the renderer's cache would be handed to the next load in place of the rebuilt one.
const NO_STORE: &str = "no-store";
const OK_STATUS: u16 = 200;

/// A request held for an answer.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RequestPaused {
    request_id: String,
    request: HeldRequest,
}

#[derive(Debug, Deserialize)]
struct HeldRequest {
    url: String,
}

/// Holds the extension's own script requests in the document of `session`.
pub(super) fn intercept(shared: &Shared, session: &str) {
    let pattern = format!("{}*", shared.extension.origin);
    let patterns = json!({
        "patterns": [{ "urlPattern": pattern, "resourceType": SCRIPT_RESOURCE }],
    });
    shared.notify(session, "Fetch.enable", &patterns);
}

/// The bundle served for `path`, once the first bundles are made.
async fn served(mut scripts: ServedScripts, path: &str) -> Option<Arc<str>> {
    let ready = timeout(BUNDLE_WAIT, scripts.wait_for(Option::is_some))
        .await
        .ok()?
        .ok()?;
    ready.as_ref()?.get(path).cloned()
}

/// Answers a held request with its bundle, or lets it go on.
pub(super) async fn on_request_paused(shared: Arc<Shared>, session: String, paused: RequestPaused) {
    let RequestPaused {
        request_id,
        request,
    } = paused;
    let path = request
        .url
        .strip_prefix(&shared.extension.origin)
        .and_then(|path| path.split(['?', '#']).next())
        .unwrap_or_default();
    let scripts = shared.state().hot.clone();
    let body = match scripts {
        Some(scripts) => served(scripts, path).await,
        None => None,
    };
    let Some(body) = body else {
        shared.notify(
            &session,
            "Fetch.continueRequest",
            &json!({ "requestId": request_id }),
        );
        return;
    };
    let answer = json!({
        "requestId": request_id,
        "responseCode": OK_STATUS,
        "responseHeaders": [
            { "name": "Content-Type", "value": JAVASCRIPT_TYPE },
            { "name": "Cache-Control", "value": NO_STORE },
        ],
        "body": &*body,
    });
    if let Err(error) = shared.call(&session, "Fetch.fulfillRequest", answer).await {
        tracing::warn!("serving the hot bundle of {path} failed: {error}");
    }
}
