//! What happens as one of the extension's scripts starts. Chrome pauses before every script with a
//! source map; before the script runs there is no frame to run code in yet, so a breakpoint goes
//! on its first top-level statement. There the background first gets the relay's helpers and the
//! events relayed worlds listen to (so the worker wakes for them), and a swapped script's latest
//! build runs in place of the loaded one, which is aborted where it paused.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::driver::cdp::session::tracking::isolated_ledger;
use crate::driver::cdp::supervisor::protocol::{
    EvaluationReply, Location, LocationsReply, Paused, SetBreakpointReply,
};
use crate::driver::cdp::supervisor::relay::{self, PERMISSION_EVENTS};
use crate::driver::cdp::supervisor::{Armed, Shared};
use crate::driver::ledger;
use crate::error::{Error, Result};
use crate::refresh::{PageRefresh, Script};
use crate::swap::SwapOrder;

const INSTRUMENTATION_REASON: &str = "instrumentation";
/// What a built script's copy name is appended as.
const SOURCE_URL_LINE: &str = "\n//# sourceURL=";
/// How long a script may take from its pause to its first statement.
const FIRST_STATEMENT_TIMEOUT: Duration = Duration::from_secs(10);

/// What runs as a script starts: something before it, something in its place, and something
/// after that.
struct Start {
    file: String,
    prelude: Option<String>,
    replacement: Option<String>,
    postlude: Option<String>,
}

/// Tells apart the copies of an injected script started from one build, since the extension may
/// inject it into one document again.
static NEXT_START: AtomicU64 = AtomicU64::new(1);
const START_QUERY: &str = "start";

/// The latest build of a starting content script: an isolated copy keeps a ledger of what it
/// leaves running, and a copy of a script the extension injects into the page's own world releases
/// the copies already there, before or after it runs as the project's swap order says.
fn content_start(origin: &str, refresh: &PageRefresh, file: &str) -> Result<Option<Start>> {
    let of_file = |scripts: &[Script]| scripts.iter().find(|script| script.file == file).cloned();
    if let Some(script) = of_file(&refresh.isolated_scripts) {
        let install = isolated_ledger(Some(origin), refresh)?;
        let begin = ledger::begin(&script.copy)?;
        return Ok(Some(Start {
            file: file.to_owned(),
            prelude: Some(format!("{install}\n;{begin}")),
            replacement: Some(script.source),
            postlude: None,
        }));
    }
    if let Some(script) = of_file(&refresh.injected_scripts) {
        let start = NEXT_START.fetch_add(1, Ordering::Relaxed);
        let unique = format!("&{START_QUERY}={start}");
        let copy = format!("{}{unique}", script.copy);
        let is_new_first = refresh.swap.order == SwapOrder::NewFirst;
        let release = ledger::release(Some(file), is_new_first.then_some(copy.as_str()))?;
        let (prelude, postlude) = if is_new_first {
            (None, Some(release))
        } else {
            (Some(release), None)
        };
        return Ok(Some(Start {
            file: file.to_owned(),
            prelude,
            replacement: Some(format!("{}{unique}", script.source)),
            postlude,
        }));
    }
    Ok(refresh.script_source(file).map(|source| Start {
        file: file.to_owned(),
        prelude: None,
        replacement: Some(source.to_owned()),
        postlude: None,
    }))
}

fn plan(shared: &Shared, session: &str, paused: &Paused) -> Result<Option<(Start, String)>> {
    let is_instrumentation = paused.reason == INSTRUMENTATION_REASON;
    let Some(script) = paused.data.as_ref().filter(|_| is_instrumentation) else {
        return Ok(None);
    };
    let Some(file) = script.url.strip_prefix(&shared.extension.origin) else {
        return Ok(None);
    };
    let is_background_script = shared.is_background_url(&script.url);
    let state = shared.state();
    let is_background = state.worker.as_deref() == Some(session) && is_background_script;
    let start = if is_background {
        let events = state
            .events
            .iter()
            .map(String::as_str)
            .chain(PERMISSION_EVENTS);
        let replacement = state
            .swapped
            .as_ref()
            .and_then(|refresh| refresh.script_source(file))
            .map(str::to_owned);
        let mut prelude = relay::worker_prelude(events)?;
        if shared.restart.is_enabled() {
            prelude.push_str(&shared.restart.capture()?);
        }
        Some(Start {
            file: file.to_owned(),
            prelude: Some(prelude),
            replacement,
            postlude: None,
        })
    } else {
        match &state.swapped {
            Some(refresh) => content_start(&shared.extension.origin, refresh, file)?,
            None => None,
        }
    };
    Ok(start.map(|start| (start, script.script_id.clone())))
}

/// Breaks on the script's first top-level statement and waits there.
async fn first_statement(
    shared: &Shared,
    session: &str,
    script_id: String,
) -> Result<(Paused, String)> {
    let start = Location {
        script_id,
        line_number: 0,
        column_number: 0,
    };
    let parameters = json!({ "start": start, "restrictToFunction": true });
    let reply = shared
        .call(session, "Debugger.getPossibleBreakpoints", parameters)
        .await?;
    let LocationsReply { locations } = serde_json::from_value(reply)?;
    let first = locations
        .into_iter()
        .next()
        .ok_or_else(|| Error::Protocol("the script has no statement".to_owned()))?;
    let reply = shared
        .call(
            session,
            "Debugger.setBreakpoint",
            json!({ "location": first }),
        )
        .await?;
    let SetBreakpointReply { breakpoint_id } = serde_json::from_value(reply)?;
    let (hit, hits) = oneshot::channel();
    let armed = Armed {
        breakpoint: breakpoint_id.clone(),
        hit,
    };
    shared.state().armed.insert(session.to_owned(), armed);
    shared.resume(session);
    let paused = timeout(FIRST_STATEMENT_TIMEOUT, hits)
        .await
        .map_err(|_elapsed| Error::Timeout("a starting script's first statement"))?
        .map_err(|_closed| Error::Protocol("the target went away as it started".to_owned()))?;
    Ok((paused, breakpoint_id))
}

async fn evaluate_on_frame(
    shared: &Shared,
    session: &str,
    frame: &str,
    expression: &str,
) -> Result<()> {
    let parameters = json!({ "callFrameId": frame, "expression": expression });
    let reply = shared
        .call(session, "Debugger.evaluateOnCallFrame", parameters)
        .await?;
    let reply: EvaluationReply = serde_json::from_value(reply)?;
    reply.outcome().map(|_value| ()).map_err(Error::Protocol)
}

async fn start(shared: &Shared, session: &str, start: Start, script_id: String) -> Result<()> {
    let (paused, breakpoint) = first_statement(shared, session, script_id).await?;
    let frame = paused
        .call_frames
        .into_iter()
        .next()
        .ok_or_else(|| Error::Protocol("the paused script has no frame".to_owned()))?;
    let Start {
        file,
        prelude,
        replacement,
        postlude,
    } = start;
    if let Some(prelude) = prelude {
        evaluate_on_frame(shared, session, &frame.call_frame_id, &prelude).await?;
    }
    if let Some(replacement) = replacement {
        match evaluate_on_frame(shared, session, &frame.call_frame_id, &replacement).await {
            Ok(()) => tracing::info!("Swapped the latest {file} in as it started"),
            Err(error) => tracing::warn!("the swapped {file} threw as it started: {error}"),
        }
        if let Some(postlude) = postlude {
            evaluate_on_frame(shared, session, &frame.call_frame_id, &postlude).await?;
        }
        // The loaded copy is aborted where it paused, before its first statement. Not awaited: the
        // termination lands only once the script runs again
        shared.notify(session, "Runtime.terminateExecution", &json!({}));
    }
    shared.resume(session);
    shared.notify(
        session,
        "Debugger.removeBreakpoint",
        &json!({ "breakpointId": breakpoint }),
    );
    Ok(())
}

/// Whether `built`, which may name its copy after its text, is the script the browser is about to
/// run.
fn is_same_script(built: &str, running: &str) -> bool {
    let built = built.trim_start_matches('\u{feff}');
    built
        .strip_prefix(running.trim_start_matches('\u{feff}'))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(SOURCE_URL_LINE))
}

/// The built source of `file` when the starting script differs from it. The browser keeps the
/// worker script it stored until the extension reloads, so a dev browser opened again on its
/// profile would run an earlier session's background.
async fn current_source(
    shared: &Shared,
    session: &str,
    script_id: &str,
    file: &str,
) -> Option<String> {
    let built = shared.state().loaded.script_source(file)?.to_owned();
    let parameters = json!({ "scriptId": script_id });
    let reply = shared
        .call(session, "Debugger.getScriptSource", parameters)
        .await
        .ok()?;
    let running = reply.get("scriptSource")?.as_str()?;
    (!is_same_script(&built, running)).then_some(built)
}

/// Handles a pause that no starting script waits on.
pub(super) async fn on_paused(shared: Arc<Shared>, session: String, paused: Paused) {
    let planned = match plan(&shared, &session, &paused) {
        Ok(planned) => planned,
        Err(error) => {
            tracing::warn!("a starting script was left as loaded: {error}");
            None
        }
    };
    let Some((mut planned, script_id)) = planned else {
        shared.resume(&session);
        return;
    };
    let is_background = shared.state().background.as_deref() == Some(planned.file.as_str());
    let is_loaded_copy = is_background && planned.replacement.is_none();
    if is_loaded_copy {
        planned.replacement = current_source(&shared, &session, &script_id, &planned.file).await;
    }
    if let Err(error) = start(&shared, &session, planned, script_id).await {
        tracing::warn!("a starting script was left as loaded: {error}");
        shared.state().armed.remove(&session);
        shared.resume(&session);
    }
    // Its script has set up `chrome` by now, or never will
    crate::driver::cdp::supervisor::worker::ready(&shared, &session);
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::supervisor::starts::is_same_script;

    #[test]
    fn a_stored_script_of_an_earlier_build_is_told_apart() {
        let built = "run(2);\n//# sourceURL=background.js?ext-dev-build=1";
        assert!(is_same_script(built, "run(2);"));
        assert!(is_same_script("run(2);", "run(2);"));
        assert!(!is_same_script(built, "run(1);"));
        assert!(!is_same_script(built, "run("));
    }
}
