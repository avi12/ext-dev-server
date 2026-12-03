//! A relayed world's `runtime.sendMessage`, handed the way the browser hands a content script's:
//! to the background and to every open page of the extension at once, the first response
//! answering it.

use std::future::Future;
use std::pin::Pin;

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::driver::cdp::access::http;
use crate::driver::cdp::access::target::CdpTarget;
use crate::driver::cdp::supervisor::relay::requests::inbound_expression;
use crate::driver::cdp::supervisor::relay::{adopt_listeners, outcome_in_worker, page_messaging};
use crate::driver::cdp::supervisor::wire::protocol::EvaluationReply;
use crate::driver::cdp::supervisor::{Relay, Shared};
use crate::error::Result;

const TARGETS_PATH: &str = "/json/list";
/// What a page answers once its listeners were found, so they are looked for once.
const ADOPTED_CHECK: &str = "globalThis.__devRelayAdopted === true";
const ADOPTED_MARK: &str = "globalThis.__devRelayAdopted = true";
/// What the browser rejects a message with when nothing listens.
const NO_RECEIVER: &str = "Could not establish connection. Receiving end does not exist.";

/// How one context's listeners took a message.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Delivered {
    is_handled: bool,
    is_responded: bool,
    value: Value,
    error: Option<String>,
}

impl Delivered {
    fn read(outcome: std::result::Result<Value, String>) -> Self {
        outcome
            .ok()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default()
    }
}

/// The sessions of the extension's open pages, found by their address.
async fn extension_pages(shared: &Shared) -> Result<Vec<String>> {
    let list = http::get(&shared.endpoint, TARGETS_PATH).await?;
    let targets: Vec<CdpTarget> = serde_json::from_str(&list)?;
    let origin = shared.extension.origin.as_str();
    let documents = shared.state().documents.clone();
    Ok(documents
        .into_iter()
        .filter(|(_, target_id)| {
            targets
                .iter()
                .any(|target| target.id.0 == *target_id && target.url.starts_with(origin))
        })
        .map(|(session, _)| session)
        .collect())
}

async fn evaluate_in_page(
    shared: &Shared,
    session: &str,
    expression: &str,
) -> std::result::Result<Value, String> {
    let parameters =
        json!({ "expression": expression, "awaitPromise": true, "returnByValue": true });
    let reply = shared
        .call(session, "Runtime.evaluate", parameters)
        .await
        .map_err(|error| error.to_string())?;
    serde_json::from_value::<EvaluationReply>(reply)
        .map_err(|error| error.to_string())?
        .outcome()
}

/// Hands `deliver` to one extension page, whose listeners are hooked and found the first time.
async fn deliver_to_page(shared: &Shared, session: String, deliver: &str) -> Delivered {
    let adopted = evaluate_in_page(
        shared,
        &session,
        &format!("{}{ADOPTED_CHECK}", page_messaging()),
    )
    .await;
    let is_adopted = adopted == Ok(Value::Bool(true));
    if !is_adopted {
        if let Err(error) = adopt_listeners(shared, &session).await {
            tracing::debug!("an extension page's listeners were not found: {error}");
        }
        evaluate_in_page(shared, &session, ADOPTED_MARK).await.ok();
    }
    Delivered::read(evaluate_in_page(shared, &session, deliver).await)
}

/// Hands a relayed world's message to the background and the extension's open pages; answers with
/// the first response, nothing when only listeners that didn't respond heard it, or the browser's
/// error when nothing listens.
pub(super) async fn deliver_message(
    shared: &Shared,
    relay: &Relay,
    request: &Value,
) -> std::result::Result<Value, String> {
    let sender_request = inbound_expression(request, relay)
        .map(|expression| expression.replacen("__devRelayInbound", "__devRelaySenderOf", 1));
    let sender = outcome_in_worker(shared, sender_request).await?;
    let message = request.get("message").cloned().unwrap_or(Value::Null);
    let deliver = json!({ "kind": "deliver", "message": message, "sender": sender });
    let deliver = format!("__devRelayInbound({deliver})");
    let pages = extension_pages(shared).await.unwrap_or_default();
    let mut deliveries: FuturesUnordered<Pin<Box<dyn Future<Output = Delivered> + Send + '_>>> =
        FuturesUnordered::new();
    for session in pages {
        deliveries.push(Box::pin(deliver_to_page(shared, session, &deliver)));
    }
    deliveries.push(Box::pin(async {
        Delivered::read(outcome_in_worker(shared, Ok(deliver.clone())).await)
    }));
    let mut is_heard = false;
    while let Some(delivered) = deliveries.next().await {
        if delivered.is_responded {
            return match delivered.error {
                Some(error) => Err(error),
                None => Ok(delivered.value),
            };
        }
        is_heard |= delivered.is_handled;
    }
    if is_heard {
        return Ok(Value::Null);
    }
    Err(NO_RECEIVER.to_owned())
}
