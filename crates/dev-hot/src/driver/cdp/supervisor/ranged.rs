//! Answers the extension's held ranged downloads from the server's own copy of them, as the
//! source would: a `206` the extension can read across origins.

use base64::prelude::{Engine, BASE64_STANDARD};
use serde_json::{json, Value};

use crate::driver::cdp::supervisor::intercept::{pass, RequestPaused};
use crate::driver::cdp::supervisor::Shared;
use crate::resume::{Answer, Ranged};

const GET_METHOD: &str = "GET";
const RANGE_HEADER: &str = "range";
const ORIGIN_HEADER: &str = "origin";
const REFERER_HEADER: &str = "referer";
const PARTIAL_CONTENT_STATUS: u16 = 206;

fn header<'headers>(headers: &'headers [(String, String)], name: &str) -> Option<&'headers str> {
    headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// A web page names itself in `Origin` or `Referer`; the extension, allowed the host, sends its
/// own origin or neither.
fn is_extension_request(headers: &[(String, String)], origin: &str) -> bool {
    match header(headers, ORIGIN_HEADER) {
        Some(sent) => sent == origin,
        None => header(headers, REFERER_HEADER).is_none(),
    }
}

fn fulfillment(request_id: &str, origin: &str, answer: &Answer) -> Value {
    let last = answer.first + answer.bytes.len().saturating_sub(1);
    let headers = [
        ("Content-Type", answer.content_type.clone()),
        ("Content-Length", answer.bytes.len().to_string()),
        (
            "Content-Range",
            format!("bytes {}-{last}/{}", answer.first, answer.total),
        ),
        ("Accept-Ranges", "bytes".to_owned()),
        ("Access-Control-Allow-Origin", origin.to_owned()),
        ("Access-Control-Allow-Credentials", "true".to_owned()),
        (
            "Access-Control-Expose-Headers",
            "Content-Length, Content-Range".to_owned(),
        ),
        ("Cache-Control", "no-store".to_owned()),
    ];
    let headers: Vec<Value> = headers
        .into_iter()
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect();
    json!({
        "requestId": request_id,
        "responseCode": PARTIAL_CONTENT_STATUS,
        "responseHeaders": headers,
        "body": BASE64_STANDARD.encode(&answer.bytes),
    })
}

/// Serves a held ranged `GET` of the extension's own; every other request goes on to the network.
pub(super) async fn answer(shared: &Shared, session: Option<&str>, paused: RequestPaused) {
    let RequestPaused {
        request_id,
        request,
    } = paused;
    let headers: Vec<(String, String)> = request
        .headers
        .into_iter()
        .filter_map(|(name, value)| Some((name, value.as_str()?.to_owned())))
        .collect();
    let origin = shared.extension.origin.trim_end_matches('/');
    let is_own = request.method == GET_METHOD && is_extension_request(&headers, origin);
    let range = header(&headers, RANGE_HEADER).filter(|_| is_own);
    let (Some(cache), Some(range)) = (&shared.resume, range) else {
        pass(shared, session, &request_id);
        return;
    };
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
    let fulfilled = shared.connection.call(
        session,
        "Fetch.fulfillRequest",
        fulfillment(&request_id, origin, &answer),
    );
    // The extension may be gone by now; its next request is answered from the same bytes
    if let Err(error) = fulfilled.await {
        tracing::debug!("resume: a held request was gone before its answer: {error}");
    }
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::supervisor::ranged::*;

    #[test]
    fn only_the_extension_names_its_own_origin_or_nothing() {
        let own = "chrome-extension://abc";
        let sent = |name: &str, value: &str| vec![(name.to_owned(), value.to_owned())];
        assert!(is_extension_request(&[], own));
        assert!(is_extension_request(&sent("Origin", own), own));
        let page = "https://www.youtube.com";
        assert!(!is_extension_request(&sent("Origin", page), own));
        assert!(!is_extension_request(&sent("Referer", page), own));
    }
}
