//! The one owner of the browser-wide request hold. `Fetch.enable` replaces its patterns on every
//! call, so every feature that holds requests is listed here, and each held request is handed to
//! the one it was held for.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::driver::cdp::supervisor::{hot, ranged, Shared};

const SCRIPT_RESOURCE: &str = "Script";

/// A request held for an answer.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RequestPaused {
    pub(super) request_id: String,
    pub(super) request: HeldRequest,
}

#[derive(Debug, Deserialize)]
pub(super) struct HeldRequest {
    pub(super) url: String,
    pub(super) method: String,
    #[serde(default)]
    pub(super) headers: Map<String, Value>,
}

/// Holds the requests of every feature now on, whichever target makes them.
pub(super) fn enable(shared: &Shared) {
    let mut patterns = Vec::new();
    if shared.state().hot.is_some() {
        let scripts = format!("{}*", shared.extension.origin);
        patterns.push(json!({ "urlPattern": scripts, "resourceType": SCRIPT_RESOURCE }));
    }
    if let Some(cache) = &shared.resume {
        let downloads = cache.url_patterns().iter();
        patterns.extend(downloads.map(|url| json!({ "urlPattern": url })));
    }
    if patterns.is_empty() {
        return;
    }
    let parameters = json!({ "patterns": patterns });
    shared.connection.notify(None, "Fetch.enable", &parameters);
}

/// Lets a held request go on to the network.
pub(super) fn pass(shared: &Shared, session: Option<&str>, request_id: &str) {
    let held = json!({ "requestId": request_id });
    shared
        .connection
        .notify(session, "Fetch.continueRequest", &held);
}

/// Answers a held request, for the extension's own files from the hot bundles and for anything
/// else from the downloads carried.
pub(super) async fn on_request_paused(
    shared: Arc<Shared>,
    session: Option<String>,
    paused: RequestPaused,
) {
    if paused.request.url.starts_with(&shared.extension.origin) {
        hot::answer(&shared, session.as_deref(), paused).await;
        return;
    }
    ranged::answer(&shared, session.as_deref(), paused).await;
}
