//! The typed shape of the messages the browser-wide connection reads, and the one way it writes a
//! command. Chrome sends more than is read here, so unknown fields are ignored.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Result;

/// A target started, and waits for this connection to let it run.
pub(super) const ATTACHED_EVENT: &str = "Target.attachedToTarget";
/// A target went away.
pub(super) const DETACHED_EVENT: &str = "Target.detachedFromTarget";
/// A target stopped before a script, or at a breakpoint.
pub(super) const PAUSED_EVENT: &str = "Debugger.paused";
/// A request an interception holds waits for an answer.
pub(super) const REQUEST_PAUSED_EVENT: &str = "Fetch.requestPaused";
/// A world called one of the dev server's bindings.
pub(super) const BINDING_EVENT: &str = "Runtime.bindingCalled";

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
pub(super) fn command(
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
pub(super) struct AttachedToTarget {
    pub(super) session_id: String,
    pub(super) target_info: TargetInfo,
    #[serde(default, rename = "waitingForDebugger")]
    pub(super) is_waiting_for_debugger: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TargetInfo {
    pub(super) target_id: String,
    #[serde(rename = "type")]
    pub(super) kind: String,
    #[serde(default)]
    pub(super) url: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DetachedFromTarget {
    pub(super) session_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Paused {
    pub(super) reason: String,
    /// The script about to run, on an instrumentation pause.
    pub(super) data: Option<PausedScript>,
    #[serde(default)]
    pub(super) hit_breakpoints: Vec<String>,
    #[serde(default)]
    pub(super) call_frames: Vec<CallFrame>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PausedScript {
    pub(super) script_id: String,
    #[serde(default)]
    pub(super) url: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CallFrame {
    pub(super) call_frame_id: String,
}

/// A place in a script.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Location {
    pub(super) script_id: String,
    pub(super) line_number: u64,
    #[serde(default)]
    pub(super) column_number: u64,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct LocationsReply {
    #[serde(default)]
    pub(super) locations: Vec<Location>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SetBreakpointReply {
    pub(super) breakpoint_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CreatedWorld {
    pub(super) execution_context_id: u64,
}

/// What an evaluation returns.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EvaluationReply {
    #[serde(default)]
    pub(super) result: EvaluatedValue,
    pub(super) exception_details: Option<ExceptionDetails>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct EvaluatedValue {
    #[serde(default)]
    pub(super) value: Value,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ExceptionDetails {
    #[serde(default)]
    pub(super) text: String,
    pub(super) exception: Option<ThrownValue>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ThrownValue {
    pub(super) description: Option<String>,
}

impl EvaluationReply {
    /// The value, or the thrown error's description.
    pub(super) fn outcome(self) -> std::result::Result<Value, String> {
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
pub(super) struct BindingCalled {
    pub(super) name: String,
    pub(super) payload: String,
    pub(super) execution_context_id: u64,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::cdp::supervisor::protocol::*;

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
