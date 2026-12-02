//! How a held request is answered over CDP.

use base64::prelude::{Engine, BASE64_STANDARD};
use serde_json::{json, Value};

/// `Fetch.fulfillRequest`'s parameters.
pub(in crate::driver::cdp::supervisor) fn fulfillment(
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
