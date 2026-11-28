//! Answers the extension's held ranged downloads from the server's own copy of them, as the
//! source would: a `206` the extension can read across origins.

use serde_json::Value;

use crate::driver::cdp::supervisor::fulfill::{cors_headers, fulfillment};
use crate::driver::cdp::supervisor::intercept::{pass, RequestPaused};
use crate::driver::cdp::supervisor::Shared;
use crate::resume::{Answer, Cache, Ranged};

const RANGE_HEADER: &str = "range";
const PARTIAL_CONTENT_STATUS: u16 = 206;

fn partial_content(request_id: &str, origin: &str, answer: &Answer) -> Value {
    let last = answer.first + answer.bytes.len().saturating_sub(1);
    let mut headers = cors_headers(origin);
    headers.extend([
        ("Content-Type", answer.content_type.clone()),
        ("Content-Length", answer.bytes.len().to_string()),
        (
            "Content-Range",
            format!("bytes {}-{last}/{}", answer.first, answer.total),
        ),
        ("Accept-Ranges", "bytes".to_owned()),
        (
            "Access-Control-Expose-Headers",
            "Content-Length, Content-Range".to_owned(),
        ),
    ]);
    fulfillment(request_id, PARTIAL_CONTENT_STATUS, headers, &answer.bytes)
}

/// Serves a held ranged `GET`; any other goes on to the network.
pub(super) async fn answer(
    shared: &Shared,
    session: Option<&str>,
    cache: &Cache,
    paused: RequestPaused,
) {
    let RequestPaused {
        request_id,
        request,
        ..
    } = paused;
    let Some(range) = request.header(RANGE_HEADER) else {
        pass(shared, session, &request_id);
        return;
    };
    let headers: Vec<(String, String)> = request
        .headers
        .iter()
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
        .collect();
    let ranged = Ranged {
        url: &request.url,
        range,
        headers: &headers,
    };
    let Some(answer) = cache.answer(ranged).await else {
        tracing::info!("resume: left {range} to the browser");
        pass(shared, session, &request_id);
        return;
    };
    tracing::info!(
        "resume: served {range} of {} bytes, {} held before it was asked",
        answer.total,
        answer.held_before
    );
    let origin = shared.extension.origin.trim_end_matches('/');
    let fulfilled = shared.connection.call(
        session,
        "Fetch.fulfillRequest",
        partial_content(&request_id, origin, &answer),
    );
    // The extension may be gone by now; its next request is answered from the same bytes
    if let Err(error) = fulfilled.await {
        tracing::debug!("resume: a held request was gone before its answer: {error}");
    }
}
