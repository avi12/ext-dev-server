//! What happens as one of the extension's scripts starts. Chrome pauses before every script with a
//! source map; before the script runs there is no frame to run code in yet, so a breakpoint goes
//! on its first top-level statement. There the background first gets the relay's helpers and the
//! events relayed worlds listen to (so the worker wakes for them), and a swapped script's latest
//! build runs in place of the loaded one, which is aborted where it paused.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::protocol::{EvaluationReply, Location, LocationsReply, Paused, SetBreakpointReply};
use super::relay::{self, PERMISSION_EVENTS};
use super::{Armed, Shared};
use crate::driver::cdp::session::tracking::TRACKER;
use crate::error::{Error, Result};

/// The background's script, as WXT builds it.
pub(super) const BACKGROUND_PATH: &str = "/background.js";
const INSTRUMENTATION_REASON: &str = "instrumentation";
/// How long a script may take from its pause to its first statement.
const FIRST_STATEMENT_TIMEOUT: Duration = Duration::from_secs(10);

/// What runs as a script starts: something before it, and something in its place.
struct Start {
    file: String,
    prelude: Option<String>,
    replacement: Option<String>,
}

fn plan(shared: &Shared, session: &str, paused: &Paused) -> Result<Option<(Start, String)>> {
    let is_instrumentation = paused.reason == INSTRUMENTATION_REASON;
    let Some(script) = paused.data.as_ref().filter(|_| is_instrumentation) else {
        return Ok(None);
    };
    let Some(file) = script.url.strip_prefix(&shared.extension.origin) else {
        return Ok(None);
    };
    let state = shared.state();
    let is_background =
        state.worker.as_deref() == Some(session) && script.url.ends_with(BACKGROUND_PATH);
    let replacement = state
        .swapped
        .as_ref()
        .and_then(|refresh| refresh.script_source(file))
        .map(str::to_owned);
    let prelude = if is_background {
        let events = state
            .events
            .iter()
            .map(String::as_str)
            .chain(PERMISSION_EVENTS);
        Some(relay::worker_prelude(events)?)
    } else {
        // An isolated copy the dev server starts keeps a record of what it leaves running
        let is_isolated = state.swapped.as_ref().is_some_and(|refresh| {
            refresh
                .isolated_scripts
                .iter()
                .any(|script| script.file == file)
        });
        (is_isolated && replacement.is_some()).then(|| TRACKER.to_owned())
    };
    let start = Start {
        file: file.to_owned(),
        prelude,
        replacement,
    };
    let is_needed = start.prelude.is_some() || start.replacement.is_some();
    Ok(is_needed.then(|| (start, script.script_id.clone())))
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
    let params = json!({ "start": start, "restrictToFunction": true });
    let reply = shared
        .call(session, "Debugger.getPossibleBreakpoints", params)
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
    let params = json!({ "callFrameId": frame, "expression": expression });
    let reply = shared
        .call(session, "Debugger.evaluateOnCallFrame", params)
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
    } = start;
    if let Some(prelude) = prelude {
        evaluate_on_frame(shared, session, &frame.call_frame_id, &prelude).await?;
    }
    if let Some(replacement) = replacement {
        match evaluate_on_frame(shared, session, &frame.call_frame_id, &replacement).await {
            Ok(()) => tracing::info!("Swapped the latest {file} in as it started"),
            Err(error) => tracing::warn!("the swapped {file} threw as it started: {error}"),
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
    if let Err(error) = start(&shared, &session, planned, script_id).await {
        tracing::warn!("a starting script was left as loaded: {error}");
        shared.state().armed.remove(&session);
        shared.resume(&session);
    }
    // Its script has set up `chrome` by now, or never will
    super::worker_ready(&shared, &session);
}
