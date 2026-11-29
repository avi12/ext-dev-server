//! A background the browser stored before the latest build. It keeps the worker script until the
//! extension reloads, even across restarts on one profile, so the extension is loaded again over
//! the debugging pipe once the stale script is under way (`chrome.runtime.reload` there leaves it
//! with no background at all). Never terminated and replaced instead: a worker whose script was
//! terminated runs no timer again.

use std::sync::Arc;

use serde_json::json;

use crate::driver::cdp::supervisor::{reconcile, Shared};

/// What a built script's copy name is appended as.
const SOURCE_URL_LINE: &str = "\n//# sourceURL=";

/// Whether `built`, which may name its copy after its text, is the script the browser is about to
/// run.
fn is_same_script(built: &str, running: &str) -> bool {
    let built = built.trim_start_matches('\u{feff}');
    built
        .strip_prefix(running.trim_start_matches('\u{feff}'))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(SOURCE_URL_LINE))
}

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
    let running = reply.get("scriptSource")?.as_str()?;
    (!is_same_script(&latest, running)).then_some(latest)
}

/// Whether the starting background `file` is stale and the extension is to reload for it. Asked
/// once per build, so a script the reload doesn't refresh runs as stored instead of looping.
pub(super) async fn claim_reload(
    shared: &Shared,
    session: &str,
    script_id: &str,
    file: &str,
) -> bool {
    let Some(latest) = newer_source(shared, session, script_id, file).await else {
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

/// Loads the extension from disk again. A refused load leaves the stored background running.
pub(super) async fn reload(shared: Arc<Shared>) {
    if let Err(error) = shared.loader.load().await {
        tracing::warn!("the extension could not be reloaded: {error}");
    }
}

/// Once the reloaded background has started, brings the frames the reload cut off back in line.
pub(super) fn finish_reload(shared: &Arc<Shared>) {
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
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::supervisor::starts::stale::is_same_script;

    #[test]
    fn a_stored_script_of_an_earlier_build_is_told_apart() {
        let built = "run(2);\n//# sourceURL=background.js?ext-dev-build=1";
        assert!(is_same_script(built, "run(2);"));
        assert!(is_same_script("run(2);", "run(2);"));
        assert!(!is_same_script(built, "run(1);"));
        assert!(!is_same_script(built, "run("));
    }
}
