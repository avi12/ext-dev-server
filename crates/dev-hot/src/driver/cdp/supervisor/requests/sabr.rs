//! The extension's held SABR requests: a response's segments are kept on their way back, and a
//! request the kept ones answer never reaches the server.

use std::time::Duration;

use base64::prelude::{Engine, BASE64_STANDARD};
use serde::Deserialize;
use serde_json::json;

use crate::continuity::resume::cors::cors_headers;
use crate::continuity::resume::sabr::{Reply, Segments};
use crate::driver::cdp::supervisor::requests::fulfill::fulfillment;
use crate::driver::cdp::supervisor::requests::intercept::{pass, RequestPaused};
use crate::driver::cdp::supervisor::Shared;

const OK_STATUS: u16 = 200;
const UMP_CONTENT_TYPE: &str = "application/vnd.yt-ump";
const CONTENT_TYPE_HEADER: &str = "content-type";
const ORIGIN_HEADER: &str = "origin";
/// A server paces a response's body; a reader gives one up after about this long.
const BODY_WAIT: Duration = Duration::from_secs(60);

/// A response body as the browser hands it over.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Body {
    body: String,
    #[serde(rename = "base64Encoded")]
    is_base64_encoded: bool,
}

/// Keeps the segments of a held response, then lets it go on to the extension.
async fn capture(shared: &Shared, session: Option<&str>, segments: &Segments, request_id: &str) {
    let held = json!({ "requestId": request_id });
    let body = shared
        .connection
        .call_within(BODY_WAIT, session, "Fetch.getResponseBody", held)
        .await
        .and_then(|body| Ok(serde_json::from_value::<Body>(body)?));
    match body {
        Ok(Body {
            body,
            is_base64_encoded: true,
        }) => {
            let Ok(response) = BASE64_STANDARD.decode(body) else {
                return pass(shared, session, request_id);
            };
            let kept = segments.capture(&response);
            let is_news = kept.segments > 0;
            if is_news {
                tracing::info!(
                    "resume: kept {} SABR segments, {} bytes",
                    kept.segments,
                    kept.bytes
                );
            }
        }
        Ok(_) => tracing::debug!("resume: a SABR response came as text"),
        // The extension gave the request up, or the browser kept no body
        Err(error) => tracing::debug!("resume: a SABR response was not read: {error}"),
    }
    pass(shared, session, request_id);
}

async fn serve(
    shared: &Shared,
    session: Option<&str>,
    request_id: &str,
    origin: &str,
    reply: Reply,
) {
    let mut headers = cors_headers(origin);
    headers.push(("Content-Type", UMP_CONTENT_TYPE.to_owned()));
    let answered = fulfillment(request_id, OK_STATUS, headers, &reply.body);
    match shared
        .connection
        .call(session, "Fetch.fulfillRequest", answered)
        .await
    {
        Ok(_) => tracing::info!(
            "resume: reused {} SABR segments, {} bytes, without asking the server",
            reply.tally.segments,
            reply.tally.bytes
        ),
        Err(error) => tracing::debug!("resume: a held request was gone before its answer: {error}"),
    }
}

/// Handles a held `POST`: at its response stage the segments are kept, before that the kept ones
/// may answer it.
pub(in crate::driver::cdp::supervisor) async fn answer(
    shared: &Shared,
    session: Option<&str>,
    segments: &Segments,
    paused: RequestPaused,
) {
    let request_id = &paused.request_id;
    if paused.is_response() {
        let is_media = paused.response_status_code == Some(OK_STATUS)
            && paused.response_headers.iter().any(|header| {
                header.name.eq_ignore_ascii_case(CONTENT_TYPE_HEADER)
                    && header.value == UMP_CONTENT_TYPE
            });
        if is_media {
            return capture(shared, session, segments, request_id).await;
        }
        return pass(shared, session, request_id);
    }
    let mut body = Vec::new();
    for entry in &paused.request.post_data_entries {
        let Some(Ok(bytes)) = entry
            .bytes
            .as_ref()
            .map(|bytes| BASE64_STANDARD.decode(bytes))
        else {
            return pass(shared, session, request_id);
        };
        body.extend(bytes);
    }
    let Some(reply) = segments.answer(&body) else {
        return pass(shared, session, request_id);
    };
    let sent_origin = paused.request.header(ORIGIN_HEADER);
    let origin = sent_origin.unwrap_or_else(|| shared.extension.origin.trim_end_matches('/'));
    serve(shared, session, request_id, origin, reply).await;
}
