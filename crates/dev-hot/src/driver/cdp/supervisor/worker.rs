//! Which of the extension's service workers is its background. A browser may hold more than one
//! worker of the extension at once (Opera keeps a redundant one beside the live one, and a reload
//! leaves the old one until the new one activates), and a redundant worker has no `chrome` left, so
//! the background is the worker that starts while the dev server watches, or a running one that is
//! still active - never simply the last one attached.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::driver::cdp::supervisor::{relay, Shared};

/// True in a running worker that is still the extension's background.
const ACTIVE_CHECK: &str =
    r#"globalThis.serviceWorker?.state !== "redundant" && Boolean(globalThis.chrome?.runtime?.id)"#;

/// Follows one of the extension's workers as it attaches: a starting one is the background, ready
/// once its first pause is handled; a running one becomes the background only while it is active.
pub(super) fn on_attached(shared: &Arc<Shared>, session: &str, is_starting: bool) {
    // A starting worker pauses as it starts, so the relayed events are followed in its first turn
    // and it wakes for them
    shared.notify(
        session,
        "Runtime.addBinding",
        &json!({ "name": relay::WORKER_BINDING }),
    );
    shared.instrument(session, true);
    if is_starting {
        shared.state().worker = Some(session.to_owned());
        return;
    }
    tokio::spawn(adopt_if_active(Arc::clone(shared), session.to_owned()));
}

/// Makes a running worker the background when it is still active.
async fn adopt_if_active(shared: Arc<Shared>, session: String) {
    let params = json!({ "expression": ACTIVE_CHECK, "returnByValue": true });
    let reply = shared.call(&session, "Runtime.evaluate", params).await;
    let is_active =
        reply.is_ok_and(|reply| reply.pointer("/result/value") == Some(&Value::Bool(true)));
    if !is_active {
        tracing::debug!("a redundant worker of the extension is left alone");
        return;
    }
    shared.state().worker = Some(session.clone());
    ready(&shared, &session);
}

/// The background's script is running: whoever waited for it may call into it.
pub(super) fn ready(shared: &Shared, session: &str) {
    let waiters = {
        let mut state = shared.state();
        if state.worker.as_deref() != Some(session) {
            return;
        }
        state.is_worker_ready = true;
        std::mem::take(&mut state.worker_waiters)
    };
    for waiter in waiters {
        waiter.send(session.to_owned()).ok();
    }
}
