//! The browser's events on the browser-wide connection: targets attaching and detaching, scripts
//! pausing, requests held and bindings called.

use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{json, Value};

use crate::driver::cdp::supervisor::carry::mirror;
use crate::driver::cdp::supervisor::starts::styles;
use crate::driver::cdp::supervisor::wire::connection::Event;
use crate::driver::cdp::supervisor::wire::protocol::{
    AttachedToTarget, BindingCalled, DetachedFromTarget, Paused, ATTACHED_EVENT, BINDING_EVENT,
    DETACHED_EVENT, PAUSED_EVENT, REQUEST_PAUSED_EVENT,
};
use crate::driver::cdp::supervisor::{relay, requests::intercept, starts, worker, Shared};
use crate::driver::ledger;
use crate::error::Result;
use crate::extension::refresh::PageRefresh;

/// A document committed in a frame.
const NAVIGATED_EVENT: &str = "Page.frameNavigated";
const CONTENT_LOADED_EVENT: &str = "Page.domContentEventFired";
const PAGE_TARGET: &str = "page";
const FRAME_TARGET: &str = "iframe";
const WORKER_TARGET: &str = "service_worker";
const TARGET_CREATED_EVENT: &str = "Target.targetCreated";
const TARGET_CHANGED_EVENT: &str = "Target.targetInfoChanged";
const TARGET_DESTROYED_EVENT: &str = "Target.targetDestroyed";
/// A context stopped; a worker keeps its session for when it starts again.
const STOPPED_EVENT: &str = "Inspector.targetCrashed";
/// A stopped context started again, held until it is resumed like a new one.
const RESTARTED_EVENT: &str = "Inspector.targetReloadedAfterCrash";
/// A page's own web worker.
const DEDICATED_WORKER_TARGET: &str = "worker";

fn attach_parameters(kinds: &[&str]) -> Value {
    let filter: Vec<Value> = kinds.iter().map(|kind| json!({ "type": kind })).collect();
    json!({
        "autoAttach": true,
        "waitForDebuggerOnStart": true,
        "flatten": true,
        "filter": filter,
    })
}

/// What the browser-wide connection attaches to.
pub(in crate::driver::cdp::supervisor) fn auto_attach_parameters() -> Value {
    attach_parameters(&[PAGE_TARGET, FRAME_TARGET, WORKER_TARGET])
}

/// The ledger script last built for attached pages, with the origin and restored globals it was
/// built for, so each page attaching under the same build reuses it.
static PAGE_LEDGER: Mutex<Option<BuiltLedger>> = Mutex::new(None);

/// A ledger script and the origin and restored globals it was built for.
type BuiltLedger = (String, Vec<String>, Arc<str>);

/// The ledger script every new document of a page runs, built once per origin and globals.
fn page_ledger(origin: &str, globals: &[String]) -> Result<Arc<str>> {
    let mut cached = PAGE_LEDGER.lock().unwrap_or_else(PoisonError::into_inner);
    let reused = cached.as_ref().filter(|(built_origin, built_globals, _)| {
        built_origin == origin && built_globals == globals
    });
    if let Some((_, _, source)) = reused {
        return Ok(Arc::clone(source));
    }
    let source: Arc<str> = ledger::install_in_web_documents(origin, globals)?.into();
    *cached = Some((origin.to_owned(), globals.to_vec(), Arc::clone(&source)));
    Ok(source)
}

/// Has every document of a page or frame keep a ledger in its own world from its first script on,
/// so the extension's copies there are known from the start.
fn keep_page_ledger(shared: &Shared, session: &str, loaded: &PageRefresh) {
    let origin = shared.extension.origin.as_str();
    let globals = &loaded.swap.restored_globals;
    let source = match page_ledger(origin, globals) {
        Ok(source) => source,
        Err(error) => {
            tracing::warn!("a page was left without a ledger: {error}");
            return;
        }
    };
    // The page agent injects the script into new documents only while it is enabled
    shared.notify(session, "Page.enable", &json!({}));
    let script = json!({ "source": &*source, "runImmediately": true });
    shared.notify(session, "Page.addScriptToEvaluateOnNewDocument", &script);
}

fn on_attached(shared: &Arc<Shared>, parent: Option<String>, event: AttachedToTarget) {
    let AttachedToTarget {
        session_id: session,
        target_info,
        is_waiting_for_debugger,
    } = event;
    let is_document = target_info.kind == PAGE_TARGET || target_info.kind == FRAME_TARGET;
    let is_own_worker =
        target_info.kind == WORKER_TARGET && shared.is_background_url(&target_info.url);
    if is_document {
        // Frames in another process are targets of their own. Service workers attach browser-wide
        // alone: a second session on one shares its pauses, and resumes a script the first still
        // holds. A page's web workers wait for a debugger too, so they are attached here to be
        // resumed
        let frames = attach_parameters(&[PAGE_TARGET, FRAME_TARGET, DEDICATED_WORKER_TARGET]);
        shared.notify(&session, "Target.setAutoAttach", &frames);
        // A new tab is attached before it has its address, which the browser may have told since
        let is_extension_page = target_info.url.starts_with(&shared.extension.origin)
            || shared
                .state()
                .mirror
                .is_own_document(&target_info.target_id);
        let (is_instrumented, loaded) = {
            let mut state = shared.state();
            state
                .documents
                .insert(session.clone(), target_info.target_id.clone());
            if let Some(parent) = parent.filter(|_| target_info.kind == FRAME_TARGET) {
                state.parents.insert(session.clone(), parent);
            }
            (state.is_instrumented, Arc::clone(&state.loaded))
        };
        if is_instrumented {
            shared.instrument(&session, true);
        }
        let is_ledger_wanted = loaded.swap.is_ledger_kept() && !is_extension_page;
        if is_ledger_wanted {
            keep_page_ledger(shared, &session, &loaded);
        }
        if is_extension_page {
            if let Err(error) = mirror::watch_page(shared, &session) {
                tracing::debug!("an extension page's changes are not followed: {error}");
            }
        }
    }
    let target = target_info.target_id;
    if is_own_worker {
        worker::on_attached(shared, &session, &target, is_waiting_for_debugger);
    }
    shared.notify(&session, "Runtime.runIfWaitingForDebugger", &json!({}));
}

/// The background's script is not running until it has started again.
fn on_stopped(shared: &Shared, session: &str) {
    let mut state = shared.state();
    let is_background = state.worker.as_deref() == Some(session);
    if is_background {
        state.is_worker_ready = false;
    }
}

fn on_detached(shared: &Shared, event: &DetachedFromTarget) {
    let mut state = shared.state();
    let session = &event.session_id;
    state.documents.remove(session);
    state.armed.remove(session);
    state.relays.retain(|relay| relay.session != *session);
    state.parents.remove(session);
    state.tab_ids.remove(session);
    state.stopped.retain(|(stopped, _)| stopped != session);
    let is_background = state.worker.as_ref() == Some(session);
    if is_background {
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

pub(in crate::driver::cdp::supervisor) fn on_event(
    shared: &Arc<Shared>,
    event: Event,
) -> Result<()> {
    let Event {
        session,
        method,
        parameters,
    } = event;
    match method.as_str() {
        ATTACHED_EVENT => on_attached(shared, session, serde_json::from_value(parameters)?),
        DETACHED_EVENT => on_detached(shared, &serde_json::from_value(parameters)?),
        PAUSED_EVENT => on_paused(
            shared,
            session.unwrap_or_default(),
            serde_json::from_value(parameters)?,
        ),
        REQUEST_PAUSED_EVENT => {
            let paused = serde_json::from_value(parameters)?;
            tokio::spawn(intercept::on_request_paused(
                Arc::clone(shared),
                session,
                paused,
            ));
        }
        TARGET_CREATED_EVENT | TARGET_CHANGED_EVENT => {
            mirror::on_target(shared, serde_json::from_value(parameters)?);
        }
        TARGET_DESTROYED_EVENT => {
            mirror::on_target_gone(shared, &serde_json::from_value(parameters)?);
        }
        NAVIGATED_EVENT => styles::on_navigated(
            shared,
            session.unwrap_or_default(),
            serde_json::from_value(parameters)?,
        ),
        CONTENT_LOADED_EVENT => styles::on_content_loaded(shared, session.unwrap_or_default()),
        STOPPED_EVENT => on_stopped(shared, &session.unwrap_or_default()),
        RESTARTED_EVENT => shared.notify(
            &session.unwrap_or_default(),
            "Runtime.runIfWaitingForDebugger",
            &json!({}),
        ),
        BINDING_EVENT => {
            let called: BindingCalled = serde_json::from_value(parameters)?;
            let is_report = called.name == mirror::STATE_BINDING;
            if is_report {
                return mirror::on_report(shared, &called.payload);
            }
            relay::on_binding_called(shared, &session.unwrap_or_default(), called);
        }
        _ => {}
    }
    Ok(())
}
