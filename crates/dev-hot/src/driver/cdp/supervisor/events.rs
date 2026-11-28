//! The browser's events on the browser-wide connection: targets attaching and detaching, scripts
//! pausing, requests held and bindings called.

use std::sync::Arc;

use serde_json::{json, Value};

use super::connection::Event;
use super::protocol::{
    AttachedToTarget, BindingCalled, DetachedFromTarget, Paused, ATTACHED_EVENT, BINDING_EVENT,
    DETACHED_EVENT, PAUSED_EVENT, REQUEST_PAUSED_EVENT,
};
use super::{intercept, relay, starts, worker, Shared};
use crate::content_scripts::World;
use crate::driver::ledger;
use crate::error::Result;
use crate::refresh::PageRefresh;

const PAGE_TARGET: &str = "page";
const FRAME_TARGET: &str = "iframe";
const WORKER_TARGET: &str = "service_worker";

fn attach_params(kinds: &[&str]) -> Value {
    let filter: Vec<Value> = kinds.iter().map(|kind| json!({ "type": kind })).collect();
    json!({
        "autoAttach": true,
        "waitForDebuggerOnStart": true,
        "flatten": true,
        "filter": filter,
    })
}

/// What the browser-wide connection attaches to.
pub(super) fn auto_attach_params() -> Value {
    attach_params(&[PAGE_TARGET, FRAME_TARGET, WORKER_TARGET])
}

/// Has every document of a page or frame keep a ledger in its own world from its first script on,
/// so the extension's copies there are known from the start.
fn keep_page_ledger(shared: &Shared, session: &str, loaded: &PageRefresh) {
    let origin = Some(shared.extension.origin.as_str());
    let source = match ledger::install(origin, World::Main, &loaded.swap.restored_globals) {
        Ok(source) => source,
        Err(error) => {
            tracing::warn!("a page was left without a ledger: {error}");
            return;
        }
    };
    // The page agent injects the script into new documents only while it is enabled
    shared.notify(session, "Page.enable", &json!({}));
    let script = json!({ "source": source, "runImmediately": true });
    shared.notify(session, "Page.addScriptToEvaluateOnNewDocument", &script);
}

fn on_attached(shared: &Arc<Shared>, event: AttachedToTarget) {
    let AttachedToTarget {
        session_id: session,
        target_info,
        waiting_for_debugger,
    } = event;
    let is_document = target_info.kind == PAGE_TARGET || target_info.kind == FRAME_TARGET;
    let is_own_worker = target_info.kind == WORKER_TARGET
        && target_info.url.starts_with(&shared.extension.origin)
        && target_info.url.ends_with(starts::BACKGROUND_PATH);
    if is_document {
        // Frames in another process are targets of their own. Workers attach browser-wide alone: a
        // second session on one shares its pauses, and resumes a script the first still holds
        let frames = attach_params(&[PAGE_TARGET, FRAME_TARGET]);
        shared.notify(&session, "Target.setAutoAttach", &frames);
        let is_extension_page = target_info.url.starts_with(&shared.extension.origin);
        let (is_instrumented, loaded) = {
            let mut state = shared.state();
            state
                .documents
                .insert(session.clone(), target_info.target_id);
            (state.is_instrumented, Arc::clone(&state.loaded))
        };
        if is_instrumented {
            shared.instrument(&session, true);
        }
        if loaded.swap.is_ledger_kept() && !is_extension_page {
            keep_page_ledger(shared, &session, &loaded);
        }
    }
    if is_own_worker {
        worker::on_attached(shared, &session, waiting_for_debugger);
    }
    shared.notify(&session, "Runtime.runIfWaitingForDebugger", &json!({}));
}

fn on_detached(shared: &Shared, event: &DetachedFromTarget) {
    let mut state = shared.state();
    let session = &event.session_id;
    state.documents.remove(session);
    state.armed.remove(session);
    state.relays.retain(|relay| relay.session != *session);
    state.stopped.retain(|(stopped, _)| stopped != session);
    if state.worker.as_ref() == Some(session) {
        state.worker = None;
        state.is_worker_ready = false;
    }
}

/// A pause either hits a breakpoint a starting script waits on, or is a new one.
fn on_paused(shared: &Arc<Shared>, session: String, paused: Paused) {
    let armed = shared.state().armed.remove(&session);
    if let Some(armed) = armed {
        if paused.hit_breakpoints.contains(&armed.breakpoint) {
            armed.hit.send(paused).ok();
            return;
        }
        // Another script paused first; the breakpoint still waits for its own
        shared.state().armed.insert(session.clone(), armed);
        shared.resume(&session);
        return;
    }
    tokio::spawn(starts::on_paused(Arc::clone(shared), session, paused));
}

pub(super) fn on_event(shared: &Arc<Shared>, event: Event) -> Result<()> {
    let Event {
        session,
        method,
        params,
    } = event;
    match method.as_str() {
        ATTACHED_EVENT => on_attached(shared, serde_json::from_value(params)?),
        DETACHED_EVENT => on_detached(shared, &serde_json::from_value(params)?),
        PAUSED_EVENT => on_paused(
            shared,
            session.unwrap_or_default(),
            serde_json::from_value(params)?,
        ),
        REQUEST_PAUSED_EVENT => {
            let paused = serde_json::from_value(params)?;
            tokio::spawn(intercept::on_request_paused(
                Arc::clone(shared),
                session,
                paused,
            ));
        }
        BINDING_EVENT => {
            let called: BindingCalled = serde_json::from_value(params)?;
            relay::on_binding_called(shared, &session.unwrap_or_default(), called);
        }
        _ => {}
    }
    Ok(())
}
