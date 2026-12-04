//! A background the browser stored before the latest build. It keeps the worker script until the
//! extension reloads, even across restarts on one profile, so the extension is loaded again over
//! the debugging pipe once the stale script is under way (`chrome.runtime.reload` there leaves it
//! with no background at all). Never terminated and replaced instead: a worker whose script was
//! terminated runs no timer again.

use crate::driver::cdp::protocol::ScriptSource;
use std::sync::Arc;

use serde_json::json;

use crate::driver::cdp::supervisor::{carry, reconcile, Shared};
use crate::extension::refresh::is_same_source;

/// The latest build of `file` when the starting script differs from it.
async fn newer_source(
    shared: &Shared,
    session: &str,
    script_id: &str,
    file: &str,
) -> Option<String> {
    let latest = {
        let state = shared.state();
        let refresh = state.swapped.as_ref().unwrap_or(&state.loaded);
        refresh.script_source(file)?.to_owned()
    };
    let parameters = json!({ "scriptId": script_id });
    let reply = shared
        .call(session, "Debugger.getScriptSource", parameters)
        .await
        .ok()?;
    let running: ScriptSource = serde_json::from_value(reply).ok()?;
    (!is_same_source(&latest, &running.script_source)).then_some(latest)
}

/// Whether `file`, starting in `session`, is one the background imports, and if so whether it is
/// a module, which runs before the worker script rather than from the middle of it.
pub(super) fn background_import(shared: &Shared, session: &str, file: &str) -> Option<bool> {
    let state = shared.state();
    let latest = state.swapped.as_ref().unwrap_or(&state.loaded);
    let is_import = state.worker.as_deref() == Some(session)
        && state.background.as_deref() != Some(file)
        && latest.is_background(file);
    is_import.then_some(latest.is_module_background)
}

/// Remembers a starting module the browser stored before the latest build.
pub(super) async fn note_module(shared: &Shared, session: &str, script_id: &str, file: &str) {
    if let Some(latest) = newer_source(shared, session, script_id, file).await {
        shared.state().stale_module = Some(latest);
    }
}

/// Whether the starting background `file` is stale and the extension is to reload for it. Asked
/// once per build, so a script the reload doesn't refresh runs as stored instead of looping.
pub(super) async fn claim_reload(
    shared: &Shared,
    session: &str,
    script_id: &str,
    file: &str,
) -> bool {
    let newer = newer_source(shared, session, script_id, file).await;
    let module = shared.state().stale_module.take();
    let Some(latest) = newer.or(module) else {
        return false;
    };
    let mut state = shared.state();
    let is_tried = state.reloaded_for.as_ref() == Some(&latest);
    if is_tried {
        tracing::warn!("the browser still runs an earlier {file} after a reload");
        return false;
    }
    state.reloaded_for = Some(latest);
    state.is_reload_pending = true;
    tracing::info!("The browser stored an earlier {file} - reloading the extension");
    true
}

/// Loads the extension from disk again, having saved what the stale background at `session` holds.
/// A refused load leaves the stored background running.
pub(super) async fn reload(shared: Arc<Shared>, session: String) {
    carry::save(&shared, Some(session)).await;
    if let Err(error) = shared.loader.load().await {
        tracing::warn!("the extension could not be reloaded: {error}");
    }
}

/// Once the reloaded background has started, brings the frames the reload cut off back in line.
pub(in crate::driver::cdp::supervisor) fn finish_reload(shared: &Arc<Shared>) {
    let loaded = {
        let mut state = shared.state();
        if !std::mem::take(&mut state.is_reload_pending) {
            return;
        }
        // The browser now runs what is on disk, the latest build
        if let Some(swapped) = state.swapped.take() {
            state.loaded = swapped;
        }
        Arc::clone(&state.loaded)
    };
    tokio::spawn(reconcile::run(
        Arc::clone(shared),
        "the extension reloaded",
        Some(loaded),
    ));
    let shared = Arc::clone(shared);
    tokio::spawn(async move { carry::restore(&shared).await });
}
