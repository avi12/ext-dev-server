//! The one owner of the browser-wide request hold. `Fetch.enable` replaces its patterns on every
//! call, so every feature that holds requests is listed here, and each held request is handed to
//! the one it was held for.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::continuity::resume::Cache;
use crate::driver::cdp::supervisor::{requests::hot, requests::ranged, requests::sabr, Shared};

const SCRIPT_RESOURCE: &str = "Script";
const RESPONSE_STAGE: &str = "Response";
const GET_METHOD: &str = "GET";
const POST_METHOD: &str = "POST";
const ORIGIN_HEADER: &str = "origin";
const REFERER_HEADER: &str = "referer";

/// A request held for an answer, or its response.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct RequestPaused {
    pub(in crate::driver::cdp::supervisor) request_id: String,
    pub(in crate::driver::cdp::supervisor) request: HeldRequest,
    pub(in crate::driver::cdp::supervisor) response_status_code: Option<u16>,
    pub(in crate::driver::cdp::supervisor) response_error_reason: Option<String>,
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) response_headers: Vec<Header>,
}

impl RequestPaused {
    pub(in crate::driver::cdp::supervisor) fn is_response(&self) -> bool {
        self.response_status_code.is_some() || self.response_error_reason.is_some()
    }
}

#[derive(Debug, Deserialize)]
pub(in crate::driver::cdp::supervisor) struct Header {
    pub(in crate::driver::cdp::supervisor) name: String,
    pub(in crate::driver::cdp::supervisor) value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct HeldRequest {
    pub(in crate::driver::cdp::supervisor) url: String,
    pub(in crate::driver::cdp::supervisor) method: String,
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) headers: Map<String, Value>,
    /// A body, in pieces.
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) post_data_entries: Vec<PostDataEntry>,
}

/// One piece of a request's body, in base64.
#[derive(Debug, Deserialize)]
pub(in crate::driver::cdp::supervisor) struct PostDataEntry {
    pub(in crate::driver::cdp::supervisor) bytes: Option<String>,
}

impl HeldRequest {
    pub(in crate::driver::cdp::supervisor) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .and_then(|(_, value)| value.as_str())
    }

    /// A web page names itself in `Origin` or `Referer`; the extension, allowed the host, sends
    /// its own origin or neither.
    fn is_from_extension(&self, origin: &str) -> bool {
        match self.header(ORIGIN_HEADER) {
            Some(sent) => sent == origin.trim_end_matches('/'),
            None => self.header(REFERER_HEADER).is_none(),
        }
    }
}

/// What `Fetch.enable` takes to hold the requests of every feature now on: the hot pages' scripts
/// under `hot_origin`, and the downloads `resume` names. Nothing while neither is on.
pub(in crate::driver::cdp::supervisor) fn patterns(
    hot_origin: Option<&str>,
    resume: Option<&Cache>,
) -> Option<Value> {
    let mut patterns = Vec::new();
    if let Some(origin) = hot_origin {
        let scripts = format!("{origin}*");
        patterns.push(json!({ "urlPattern": scripts, "resourceType": SCRIPT_RESOURCE }));
    }
    if let Some(cache) = resume {
        let downloads = cache.url_patterns().iter();
        patterns.extend(downloads.map(|url| json!({ "urlPattern": url })));
        for url in cache.sabr_patterns() {
            patterns.push(json!({ "urlPattern": url }));
            patterns.push(json!({ "urlPattern": url, "requestStage": RESPONSE_STAGE }));
        }
    }
    (!patterns.is_empty()).then(|| json!({ "patterns": patterns }))
}

/// Holds the requests of every feature now on, whichever target makes them.
pub(in crate::driver::cdp::supervisor) fn enable(shared: &Shared) {
    let origin = shared.extension.origin.as_str();
    let hot_origin = shared.state().hot.is_some().then_some(origin);
    if let Some(parameters) = patterns(hot_origin, shared.resume.as_ref()) {
        shared.connection.notify(None, "Fetch.enable", &parameters);
    }
}

/// Lets a held request, or its response, go on.
pub(in crate::driver::cdp::supervisor) fn pass(
    shared: &Shared,
    session: Option<&str>,
    request_id: &str,
) {
    let held = json!({ "requestId": request_id });
    shared
        .connection
        .notify(session, "Fetch.continueRequest", &held);
}

/// Answers a held request, for the extension's own files from the hot bundles and for anything
/// else from the downloads carried, which are only ever the extension's own.
pub(in crate::driver::cdp::supervisor) async fn on_request_paused(
    shared: Arc<Shared>,
    session: Option<String>,
    paused: RequestPaused,
) {
    let session = session.as_deref();
    if paused.request.url.starts_with(&shared.extension.origin) {
        hot::answer(&shared, session, paused).await;
        return;
    }
    let is_own = paused.request.is_from_extension(&shared.extension.origin);
    let Some(cache) = shared.resume.as_ref().filter(|_| is_own) else {
        pass(&shared, session, &paused.request_id);
        return;
    };
    match paused.request.method.as_str() {
        POST_METHOD => sabr::answer(&shared, session, cache.sabr(), paused).await,
        GET_METHOD if !paused.is_response() => {
            ranged::answer(&shared, session, cache, paused).await;
        }
        _ => pass(&shared, session, &paused.request_id),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Map};

    use crate::driver::cdp::supervisor::requests::intercept::HeldRequest;

    #[test]
    fn only_the_extension_names_its_own_origin_or_nothing() {
        let own = "chrome-extension://abc";
        let is_own = |headers: &[(&str, &str)]| {
            let headers: Map<_, _> = headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), json!(value)))
                .collect();
            let request = HeldRequest {
                url: String::new(),
                method: String::new(),
                headers,
                post_data_entries: Vec::new(),
            };
            request.is_from_extension("chrome-extension://abc/")
        };
        assert!(is_own(&[]));
        assert!(is_own(&[("Origin", own)]));
        let page = "https://www.youtube.com";
        assert!(!is_own(&[("Origin", page)]));
        assert!(!is_own(&[("Referer", page)]));
    }
}
