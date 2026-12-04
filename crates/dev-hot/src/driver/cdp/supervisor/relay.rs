//! The extension APIs of a content script whose own world can't reach the extension: one the
//! extension never ran in (its host access was granted after the page loaded), or one a reload cut
//! off. The dev server makes the browser's own isolated world for the frame, and its `chrome` (and
//! `browser`) hands every call to the dev server over a binding; the dev server runs the call in
//! the extension's background and answers. Event listeners are added there once per event and
//! their calls sent back to every relayed world. Everything is the extension's own state: storage,
//! permissions and the rest are read and written by the extension itself.

mod adopt;
mod frame_ids;
mod messaging;
mod pages;
mod position;
mod requests;
mod shim;
mod tabs;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::driver::cdp::supervisor::wire::protocol::{BindingCalled, EvaluationReply};
use crate::driver::cdp::supervisor::{reconcile, Relay, Shared};
use crate::error::{Error, Result};

pub(super) use self::adopt::adopt_listeners;
pub(super) use self::frame_ids::frame_of;
use self::messaging::{deliver_tab_message, forward_messaging, TAB_EVENTS};
pub(super) use self::pages::extension_pages;
pub(super) use self::requests::RESET_EXPRESSION;
use self::requests::{
    answer_expression, call_expression, emit_expression, listen_expression, Relayed, Request,
};
pub(super) use self::shim::{page_messaging, page_shim, worker_prelude, ShimConfig};
pub(super) use self::tabs::{remember_tab, tab_of};

/// What a relayed world calls with its requests.
pub(super) const PAGE_BINDING: &str = "__devRelay";
/// What the background calls with the events relayed worlds listen to.
pub(super) const WORKER_BINDING: &str = "__devRelayEvent";
/// The events the dev server itself follows, to keep each frame's scripts in line with the
/// extension's host access.
pub(super) const PERMISSION_EVENTS: [&str; 2] = ["permissions.onAdded", "permissions.onRemoved"];
/// What the background reports once the extension's own call has changed the content scripts it
/// registers at runtime; no extension event carries it.
const REGISTRATION_EVENT: &str = "scripting.registrationChanged";
/// How long a sleeping background may take to start.
const WORKER_START_TIMEOUT: Duration = Duration::from_secs(5);
/// The background's session, starting it first when it sleeps.
pub(super) async fn worker(shared: &Shared) -> Result<String> {
    let (waiter, started) = oneshot::channel();
    let page = {
        let mut state = shared.state();
        if let Some(worker) = state.worker.clone().filter(|_| state.is_worker_ready) {
            return Ok(worker);
        }
        state.worker_waiters.push(waiter);
        // A worker that is starting only needs waiting for
        state
            .documents
            .keys()
            .next()
            .cloned()
            .filter(|_| state.worker.is_none())
    };
    // Any page may start an extension's worker
    if let Some(page) = page {
        shared.notify(&page, "ServiceWorker.enable", &json!({}));
        let scope = json!({ "scopeURL": shared.extension.origin });
        shared.notify(&page, "ServiceWorker.startWorker", &scope);
    }
    timeout(WORKER_START_TIMEOUT, started)
        .await
        .map_err(|_elapsed| Error::Timeout("the background to start"))?
        .map_err(|_closed| Error::Protocol("the background did not start".to_owned()))
}

/// Evaluates `expression` in the background, after its helpers, waiting on its promise.
pub(super) async fn in_worker(
    shared: &Shared,
    expression: &str,
) -> Result<std::result::Result<Value, String>> {
    let session = worker(shared).await?;
    // A worker that started before the dev server joined follows its events from the first call
    let (events, tabs): (_, Vec<i64>) = {
        let state = shared.state();
        let tabs = state.relays.iter().filter_map(|relay| relay.tab_id);
        (state.events.clone(), tabs.collect())
    };
    let followed = events.iter().map(String::as_str).chain(PERMISSION_EVENTS);
    let prelude = worker_prelude(followed, tabs)?;
    let parameters = json!({
        "expression": format!("{prelude}{expression}"),
        "awaitPromise": true,
        "returnByValue": true,
    });
    let reply = shared
        .call(&session, "Runtime.evaluate", parameters)
        .await?;
    let reply: EvaluationReply = serde_json::from_value(reply)?;
    Ok(reply.outcome())
}

/// The background's answer to `expression`, or why there is none.
async fn outcome_in_worker(
    shared: &Shared,
    expression: Result<String>,
) -> std::result::Result<Value, String> {
    match expression {
        Ok(expression) => in_worker(shared, &expression)
            .await
            .unwrap_or_else(|error| Err(error.to_string())),
        Err(error) => Err(error.to_string()),
    }
}

/// Evaluates `expression` in the background, the outcome told by `what` in the log alone.
async fn tell_worker(shared: &Shared, expression: Result<String>, what: &str) {
    if let Err(error) = outcome_in_worker(shared, expression).await {
        tracing::debug!("{what} did not reach the background: {error}");
    }
}

async fn answer_call(shared: &Shared, relay: &Relay, id: u64, path: &str, args: &[Value]) {
    let outcome = outcome_in_worker(shared, call_expression(path, args)).await;
    answer(shared, relay, id, &outcome);
}

/// Hands a relayed world the answer to its request `id`.
fn answer(shared: &Shared, relay: &Relay, id: u64, outcome: &std::result::Result<Value, String>) {
    match answer_expression(id, outcome) {
        Ok(expression) => {
            let parameters = json!({ "expression": expression, "contextId": relay.context_id });
            shared.notify(&relay.session, "Runtime.evaluate", &parameters);
        }
        Err(error) => tracing::warn!("a relayed call went unanswered: {error}"),
    }
}

async fn follow(shared: Arc<Shared>, path: String) {
    let outcome = match listen_expression(&path) {
        Ok(expression) => in_worker(&shared, &expression).await,
        Err(error) => Err(error),
    };
    if let Err(error) = outcome {
        tracing::warn!("chrome.{path} is not relayed: {error}");
    }
}

/// Hands the relayed worlds it is for one of the background's events.
fn emit(shared: &Shared, event: &Relayed) -> Result<()> {
    let expression = emit_expression(event)?;
    let relays = shared.state().relays.clone();
    for relay in relays.iter().filter(|relay| event.is_for(relay)) {
        let parameters = json!({ "expression": expression, "contextId": relay.context_id });
        shared.notify(&relay.session, "Runtime.evaluate", &parameters);
    }
    Ok(())
}

/// A relayed world's request, or one of the background's events.
pub(super) fn on_binding_called(shared: &Arc<Shared>, session: &str, called: BindingCalled) {
    let BindingCalled {
        name,
        payload,
        execution_context_id,
    } = called;
    let is_background_event = name == WORKER_BINDING;
    if is_background_event {
        let outcome = serde_json::from_str::<Relayed>(&payload)
            .map_err(Error::from)
            .and_then(|event| {
                let is_tab_message = TAB_EVENTS.contains(&event.path.as_str());
                if is_tab_message {
                    tokio::spawn(deliver_tab_message(Arc::clone(shared), event));
                    return Ok(());
                }
                let is_registration = event.path == REGISTRATION_EVENT;
                if is_registration {
                    tokio::spawn(reconcile::run(
                        Arc::clone(shared),
                        "the extension's registered content scripts changed",
                        None,
                    ));
                    return Ok(());
                }
                if PERMISSION_EVENTS.contains(&event.path.as_str()) {
                    tokio::spawn(reconcile::run(
                        Arc::clone(shared),
                        "the extension's host access changed",
                        None,
                    ));
                }
                emit(shared, &event)
            });
        if let Err(error) = outcome {
            tracing::debug!("a background event was not relayed: {error}");
        }
        return;
    }
    let relay = shared
        .state()
        .relays
        .iter()
        .find(|relay| relay.session == *session && relay.context_id == execution_context_id)
        .cloned();
    let Some(relay) = relay.filter(|_| name == PAGE_BINDING) else {
        return;
    };
    match Request::parse(&payload) {
        Ok(Request::Call { id, path, args }) => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move { answer_call(&shared, &relay, id, &path, &args).await });
        }
        Ok(Request::Listen { path }) => {
            let is_new = shared.state().events.insert(path.clone());
            if is_new {
                tokio::spawn(follow(Arc::clone(shared), path));
            }
        }
        Ok(Request::Messaging(request)) => {
            tokio::spawn(forward_messaging(Arc::clone(shared), relay, request));
        }
        Err(error) => tracing::warn!("a relayed request was refused: {error}"),
    }
}
