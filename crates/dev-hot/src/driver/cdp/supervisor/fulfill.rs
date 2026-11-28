//! The answers the server gives held requests itself, readable across origins as the source's
//! would be.

use base64::prelude::{Engine, BASE64_STANDARD};
use serde_json::{json, Value};

/// The headers letting `origin` read an answer, credentials included, and keeping it uncached.
pub(super) fn cors_headers(origin: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Access-Control-Allow-Origin", origin.to_owned()),
        ("Access-Control-Allow-Credentials", "true".to_owned()),
        ("Cache-Control", "no-store".to_owned()),
    ]
}

/// `Fetch.fulfillRequest`'s parameters.
pub(super) fn fulfillment(
    request_id: &str,
    status: u16,
    headers: Vec<(&str, String)>,
    body: &[u8],
) -> Value {
    let headers: Vec<Value> = headers
        .into_iter()
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect();
    json!({
        "requestId": request_id,
        "responseCode": status,
        "responseHeaders": headers,
        "body": BASE64_STANDARD.encode(body),
    })
}
