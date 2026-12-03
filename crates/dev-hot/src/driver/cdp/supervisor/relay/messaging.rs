//! Messages and ports between relayed worlds and the background.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::driver::cdp::supervisor::relay::pages::deliver_message;
use crate::driver::cdp::supervisor::relay::requests::{
    delivered_expression, emit_expression, inbound_expression, Relayed,
};
use crate::driver::cdp::supervisor::relay::{answer, outcome_in_worker, tell_worker};
use crate::driver::cdp::supervisor::wire::protocol::EvaluationReply;
use crate::driver::cdp::supervisor::{Relay, Shared};

/// What the background sends a relayed tab with `tabs.sendMessage`, and opens to it with
/// `tabs.connect`: each awaits the answers of the tab's relayed worlds.
pub(super) const TAB_EVENTS: [&str; 2] = ["__tabMessage", "__tabConnect"];
/// A relayed world's `runtime.sendMessage`.
const MESSAGE_KIND: &str = "message";
/// Hands a message the background sent a relayed tab to the tab's relayed worlds, then tells the
/// background how many it reached, so it knows when every one has answered.
pub(super) async fn deliver_tab_message(shared: Arc<Shared>, event: Relayed) {
    let Some(message_id) = event.args.first().cloned() else {
        return;
    };
    let expression = match emit_expression(&event) {
        Ok(expression) => expression,
        Err(error) => {
            tracing::debug!("a message to a relayed tab was not handed on: {error}");
            return;
        }
    };
    let relays = shared.state().relays.clone();
    let mut reached = 0;
    for relay in relays.iter().filter(|relay| event.is_for(relay)) {
        let parameters = json!({ "expression": expression, "contextId": relay.context_id });
        let reply = shared
            .call(&relay.session, "Runtime.evaluate", parameters)
            .await;
        let is_reached = reply
            .ok()
            .and_then(|reply| serde_json::from_value::<EvaluationReply>(reply).ok())
            .is_some_and(|reply| reply.outcome().is_ok());
        reached += usize::from(is_reached);
    }
    let told = delivered_expression(&message_id, reached);
    tell_worker(&shared, told, "a relayed tab's message count").await;
}

/// Hands the background a relayed world's message or port traffic, and the world the answer to a
/// message.
pub(super) async fn forward_messaging(shared: Arc<Shared>, relay: Relay, request: Value) {
    let is_message = request.get("kind").and_then(Value::as_str) == Some(MESSAGE_KIND);
    if is_message {
        let outcome = deliver_message(&shared, &relay, &request).await;
        if let Some(id) = request.get("id").and_then(Value::as_u64) {
            answer(&shared, &relay, id, &outcome);
        }
        return;
    }
    let outcome = outcome_in_worker(&shared, inbound_expression(&request, &relay)).await;
    let Some(id) = request.get("id").and_then(Value::as_u64) else {
        if let Err(error) = outcome {
            tracing::debug!("a relayed world's message went unanswered: {error}");
        }
        return;
    };
    answer(&shared, &relay, id, &outcome);
}
