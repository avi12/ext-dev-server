//! The typed shape of the messages the browser-wide connection reads, and the one way it writes a
//! command. Chrome sends more than is read here, so unknown fields are ignored.

use crate::driver::cdp::protocol::TargetInfo;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Result;

/// A target started, and waits for this connection to let it run.
pub(in crate::driver::cdp::supervisor) const ATTACHED_EVENT: &str = "Target.attachedToTarget";
/// A target went away.
pub(in crate::driver::cdp::supervisor) const DETACHED_EVENT: &str = "Target.detachedFromTarget";
/// A target stopped before a script, or at a breakpoint.
pub(in crate::driver::cdp::supervisor) const PAUSED_EVENT: &str = "Debugger.paused";
/// A request an interception holds waits for an answer.
pub(in crate::driver::cdp::supervisor) const REQUEST_PAUSED_EVENT: &str = "Fetch.requestPaused";
/// A world called one of the dev server's bindings.
pub(in crate::driver::cdp::supervisor) const BINDING_EVENT: &str = "Runtime.bindingCalled";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Command<'request> {
    id: u64,
    method: &'request str,
    #[serde(rename = "params")]
    parameters: &'request Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<&'request str>,
}

/// The message text of one command, sent to the browser or, with `session`, to one target.
pub(in crate::driver::cdp::supervisor) fn command(
    id: u64,
    method: &str,
    parameters: &Value,
    session: Option<&str>,
) -> Result<String> {
    Ok(serde_json::to_string(&Command {
        id,
        method,
        parameters,
        session_id: session,
    })?)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct AttachedToTarget {
    pub(in crate::driver::cdp::supervisor) session_id: String,
    pub(in crate::driver::cdp::supervisor) target_info: TargetInfo,
    #[serde(default, rename = "waitingForDebugger")]
    pub(in crate::driver::cdp::supervisor) is_waiting_for_debugger: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct DetachedFromTarget {
    pub(in crate::driver::cdp::supervisor) session_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct Paused {
    pub(in crate::driver::cdp::supervisor) reason: String,
    /// The script about to run, on an instrumentation pause.
    pub(in crate::driver::cdp::supervisor) data: Option<PausedScript>,
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) hit_breakpoints: Vec<String>,
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) call_frames: Vec<CallFrame>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct PausedScript {
    pub(in crate::driver::cdp::supervisor) script_id: String,
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) url: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct CallFrame {
    pub(in crate::driver::cdp::supervisor) call_frame_id: String,
}

/// A place in a script.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct Location {
    pub(in crate::driver::cdp::supervisor) script_id: String,
    pub(in crate::driver::cdp::supervisor) line_number: u64,
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) column_number: u64,
}

#[derive(Debug, Default, Deserialize)]
pub(in crate::driver::cdp::supervisor) struct LocationsReply {
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) locations: Vec<Location>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct SetBreakpointReply {
    pub(in crate::driver::cdp::supervisor) breakpoint_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct CreatedWorld {
    pub(in crate::driver::cdp::supervisor) execution_context_id: u64,
}

/// The parameters of a `Runtime.evaluate` whose value, or settled promise, is read.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct Evaluate<'expression> {
    expression: &'expression str,
    #[serde(rename = "awaitPromise")]
    should_await_promise: bool,
    #[serde(rename = "returnByValue")]
    should_return_by_value: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_id: Option<u64>,
    /// Whether it runs as the user's own act, which some APIs ask for.
    #[serde(rename = "userGesture")]
    is_user_gesture: bool,
}

impl<'expression> Evaluate<'expression> {
    pub(in crate::driver::cdp::supervisor) const fn new(expression: &'expression str) -> Self {
        Self {
            expression,
            should_await_promise: true,
            should_return_by_value: true,
            context_id: None,
            is_user_gesture: false,
        }
    }

    /// The same evaluation in one context rather than the session's default.
    pub(in crate::driver::cdp::supervisor) const fn in_context(self, context_id: u64) -> Self {
        Self {
            context_id: Some(context_id),
            ..self
        }
    }

    /// The same evaluation as the user's act.
    pub(in crate::driver::cdp::supervisor) const fn by_user(self) -> Self {
        Self {
            is_user_gesture: true,
            ..self
        }
    }
}

/// What an evaluation returns.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct EvaluationReply {
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) result: EvaluatedValue,
    pub(in crate::driver::cdp::supervisor) exception_details: Option<ExceptionDetails>,
}

#[derive(Debug, Default, Deserialize)]
pub(in crate::driver::cdp::supervisor) struct EvaluatedValue {
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) value: Value,
}

#[derive(Debug, Default, Deserialize)]
pub(in crate::driver::cdp::supervisor) struct ExceptionDetails {
    #[serde(default)]
    pub(in crate::driver::cdp::supervisor) text: String,
    pub(in crate::driver::cdp::supervisor) exception: Option<ThrownValue>,
}

#[derive(Debug, Default, Deserialize)]
pub(in crate::driver::cdp::supervisor) struct ThrownValue {
    pub(in crate::driver::cdp::supervisor) description: Option<String>,
}

impl EvaluationReply {
    /// The value, or the thrown error's description.
    pub(in crate::driver::cdp::supervisor) fn outcome(self) -> std::result::Result<Value, String> {
        match self.exception_details {
            Some(details) => Err(details
                .exception
                .and_then(|thrown| thrown.description)
                .unwrap_or(details.text)),
            None => Ok(self.result.value),
        }
    }
}

/// A binding called by a world.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct BindingCalled {
    pub(in crate::driver::cdp::supervisor) name: String,
    pub(in crate::driver::cdp::supervisor) payload: String,
    pub(in crate::driver::cdp::supervisor) execution_context_id: u64,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::cdp::supervisor::wire::protocol::*;

    #[test]
    fn a_command_to_a_target_names_its_session() -> Result<()> {
        const COMMAND_ID: u64 = 3;
        let text = command(COMMAND_ID, "Debugger.resume", &json!({}), Some("s"))?;
        let expected =
            json!({"id": 3, "method": "Debugger.resume", "params": {}, "sessionId": "s"});
        assert_eq!(serde_json::from_str::<Value>(&text)?, expected);
        Ok(())
    }

    #[test]
    fn a_pause_before_a_script_names_it() -> Result<()> {
        let paused: Paused = serde_json::from_value(json!({
            "reason": "instrumentation",
            "data": {"scriptId": "7", "url": "chrome-extension://a/b.js", "sourceMapURL": "x"},
            "callFrames": [{"callFrameId": "f", "location": {}}],
        }))?;
        assert_eq!(
            paused.data.map(|data| data.url).as_deref(),
            Some("chrome-extension://a/b.js")
        );
        assert_eq!(paused.hit_breakpoints, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn a_thrown_evaluation_reads_as_its_error() -> Result<()> {
        let thrown: EvaluationReply = serde_json::from_value(json!({
            "result": {"type": "object"},
            "exceptionDetails": {"text": "Uncaught", "exception": {"description": "Error: no"}},
        }))?;
        assert_eq!(thrown.outcome(), Err("Error: no".to_owned()));
        let value: EvaluationReply =
            serde_json::from_value(json!({"result": {"type": "number", "value": 2}}))?;
        assert_eq!(value.outcome(), Ok(json!(2)));
        Ok(())
    }
}
