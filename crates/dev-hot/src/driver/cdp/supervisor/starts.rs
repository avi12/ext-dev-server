//! What happens as one of the extension's scripts starts. Chrome pauses before every script with a
//! source map; before the script runs there is no frame to run code in yet, so a breakpoint goes
//! on its first top-level statement. There the background first gets the relay's helpers and the
//! events relayed worlds listen to (so the worker wakes for them), and a swapped content script's
//! latest build runs in place of the loaded one, which is aborted where it paused. A stale
//! background has the extension loaded again instead (`stale`).

pub(super) mod stale;
pub(super) mod styles;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::continuity::swap::SwapOrder;
use crate::driver::cdp::session::tracking::isolated_ledger;
use crate::driver::cdp::supervisor::carry::mirror::STATE_BINDING;
use crate::driver::cdp::supervisor::relay::{self, PERMISSION_EVENTS};
use crate::driver::cdp::supervisor::wire::protocol::{
    EvaluationReply, Location, LocationsReply, Paused, SetBreakpointReply,
};
use crate::driver::cdp::supervisor::{Armed, Shared};
use crate::driver::ledger;
use crate::error::{Error, Result};
use crate::extension::refresh::{PageRefresh, Script};

const INSTRUMENTATION_REASON: &str = "instrumentation";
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
fn content_start<'refresh>(
    origin: &str,
    refresh: &'refresh PageRefresh,
    file: &str,
) -> Result<Option<Start>> {
    let of_file = |scripts: &'refresh [Script]| scripts.iter().find(|script| script.file == file);
    if let Some(script) = of_file(&refresh.isolated_scripts) {
        let install = isolated_ledger(Some(origin), refresh)?;
        let begin = ledger::begin(&script.copy)?;
        return Ok(Some(Start {
            file: file.to_owned(),
            prelude: Some(format!("{install}\n;{begin}")),
            replacement: Some(script.source.to_string()),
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
    let mut state = shared.state();
    let latest = state.swapped.as_ref().unwrap_or(&state.loaded);
    let is_module = latest.is_module_background && latest.is_background(file);
    // Modules run before the worker script that imports them, so each gets the hooks
    let is_background =
        state.worker.as_deref() == Some(session) && (is_background_script || is_module);
    let is_worker = state.worker.as_deref() == Some(session);
    let is_worker_import = is_worker && latest.is_background(file);
    let start = if is_background {
        let events = state
            .events
            .iter()
            .map(String::as_str)
            .chain(PERMISSION_EVENTS);
        let tabs = state.relays.iter().filter_map(|relay| relay.tab_id);
        let mut prelude = relay::worker_prelude(events, tabs)?;
        if shared.restart.is_enabled() {
            prelude.push_str(&shared.restart.capture()?);
            prelude.push_str(&shared.restart.report(STATE_BINDING)?);
        }
        // A reloaded extension's `storage.session` and alarms are back before its first statement
        prelude.push_str(&state.carried.prelude()?);
        Some(Start {
            file: file.to_owned(),
            prelude: Some(prelude),
            replacement: None,
            postlude: None,
        })
    } else if is_worker_import {
        // A classic worker's import is only compared with the build, never replaced: a stale one
        // has the extension loaded again
        Some(Start {
            file: file.to_owned(),
            prelude: None,
            replacement: None,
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

/// Handles a pause that no starting script waits on.
pub(super) async fn on_paused(shared: Arc<Shared>, session: String, paused: Paused) {
    let planned = match plan(&shared, &session, &paused) {
        Ok(planned) => planned,
        Err(error) => {
            tracing::warn!("a starting script was left as loaded: {error}");
            None
        }
    };
    let Some((planned, script_id)) = planned else {
        shared.resume(&session);
        return;
    };
    let is_background = shared.state().background.as_deref() == Some(planned.file.as_str());
    let import = stale::background_import(&shared, &session, &planned.file);
    let is_module = import == Some(true);
    if is_module {
        stale::note_module(&shared, &session, &script_id, &planned.file).await;
    }
    let is_checked = is_background || import == Some(false);
    let is_stale =
        is_checked && stale::claim_reload(&shared, &session, &script_id, &planned.file).await;
    if let Err(error) = start(&shared, &session, planned, script_id).await {
        tracing::warn!("a starting script was left as loaded: {error}");
        shared.state().armed.remove(&session);
        shared.resume(&session);
    }
    if is_stale {
        // Not told as ready: whoever waits on the background gets the reloaded one
        tokio::spawn(stale::reload(shared, session));
        return;
    }
    // An import runs before the worker script has set up, or from the middle of it
    if import.is_some() {
        return;
    }
    // Its script has set up `chrome` by now, or never will
    crate::driver::cdp::supervisor::worker::ready(&shared, &session);
    if is_background {
        stale::finish_reload(&shared);
    }
}
