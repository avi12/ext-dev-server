//! What a target sends back: replies, events and the frames and contexts they describe.

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

/// The event naming each execution context of a target.
pub const CONTEXT_CREATED_EVENT: &str = "Runtime.executionContextCreated";

/// The event naming each script a target has parsed, once its debugger is on.
pub const SCRIPT_PARSED_EVENT: &str = "Debugger.scriptParsed";

const ISOLATED_CONTEXT_KIND: &str = "isolated";

/// What `DOMDebugger.getEventListeners` returns.
#[derive(Debug, Deserialize)]
pub struct EventListeners {
    /// One entry per listener.
    pub listeners: Vec<EventListener>,
}

/// One DOM event listener.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventListener {
    /// The event type.
    #[serde(rename = "type")]
    pub kind: String,
    /// Whether it listens in the capture phase.
    #[serde(rename = "useCapture")]
    pub is_capture: bool,
    /// The listener function, present for an object of an object group.
    pub handler: Option<RemoteObject>,
    /// The script the listener is defined in.
    #[serde(default, rename = "scriptId")]
    pub script_id: String,
}

/// What `Runtime.queryObjects` returns.
#[derive(Debug, Deserialize)]
pub struct QueriedObjects {
    /// The array holding them.
    pub objects: RemoteObject,
}

/// A value in the target, by value or by reference.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteObject {
    /// The value, when it was asked for by value.
    pub value: Option<Value>,
    /// The handle, when it was asked for by reference.
    pub object_id: Option<String>,
}

/// A reply that hands back one remote object, as an evaluation or a function call does.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectReply {
    /// The object handed back.
    #[serde(default)]
    pub result: RemoteObject,
    /// What the evaluation threw.
    pub exception_details: Option<Value>,
}

impl ObjectReply {
    /// The value handed back by value, when it is a `T`.
    pub fn value<T: DeserializeOwned>(reply: Value) -> Option<T> {
        let reply: Self = serde_json::from_value(reply).ok()?;
        serde_json::from_value(reply.result.value?).ok()
    }
}

/// A target as `Target.getTargets` and the target events describe it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetInfo {
    /// The browser's name for the target.
    pub target_id: String,
    /// What the target is, as `page` or `service_worker`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The address it is at.
    #[serde(default)]
    pub url: String,
    /// Its title.
    #[serde(default)]
    pub title: String,
}

/// What `Target.getTargets` returns.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetInfos {
    /// Every target of the browser.
    #[serde(default)]
    pub target_infos: Vec<TargetInfo>,
}

/// What `Target.createTarget` returns.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedTarget {
    /// The new target.
    pub target_id: String,
}

/// The parameters of the script-parsed event.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptParsed {
    /// The id its text is asked for by.
    pub script_id: String,
    /// Where it was loaded from.
    #[serde(default)]
    pub url: String,
    /// The context it ran in.
    #[serde(default)]
    pub execution_context_id: u64,
    /// Whether it is an ES module.
    #[serde(default, rename = "isModule")]
    pub is_module: bool,
}

/// What `Runtime.compileScript` returns.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledScript {
    /// Present only when the script doesn't parse.
    pub exception_details: Option<ExceptionDetails>,
}

/// Why a script didn't parse.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExceptionDetails {
    /// The line, counted from 0.
    pub line_number: u64,
    /// The thrown error.
    pub exception: ThrownError,
}

/// A thrown error, as far as it is read.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ThrownError {
    /// Its kind and message.
    pub description: String,
}

/// What `Runtime.globalLexicalScopeNames` returns.
#[derive(Debug, Deserialize)]
pub struct LexicalScopeNames {
    /// The declared names.
    #[serde(default)]
    pub names: Vec<String>,
}

/// What `Debugger.getScriptSource` returns.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptSource {
    /// The script's text.
    pub script_source: String,
}

/// One message from a target: the reply to a command (`id`) or an event (no `id`).
#[derive(Debug, Deserialize)]
pub struct Incoming {
    /// The command this answers.
    pub id: Option<u64>,
    /// The command's result.
    pub result: Option<Value>,
    /// Why the command failed.
    pub error: Option<Value>,
    /// The event's name.
    pub method: Option<String>,
    /// The event's parameters.
    #[serde(rename = "params")]
    pub parameters: Option<Value>,
}

/// What `Page.getFrameTree` returns.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameTreeResult {
    /// The target's top frame and its descendants.
    pub frame_tree: FrameTree,
}

/// One frame and its child frames.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameTree {
    /// The frame itself.
    pub frame: Frame,
    /// The frames inside it.
    #[serde(default)]
    pub child_frames: Vec<FrameTree>,
}

/// One frame.
#[derive(Debug, Deserialize)]
pub struct Frame {
    /// The frame id contexts refer to.
    pub id: String,
    /// The document's URL.
    pub url: String,
}

/// The parameters of the context-created event.
#[derive(Debug, Deserialize)]
pub struct ContextCreated {
    /// The new context.
    pub context: ExecutionContext,
}

/// One execution context.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionContext {
    /// The id evaluations target.
    pub id: u64,
    /// The extension's name, on a content script's context.
    #[serde(default)]
    pub name: String,
    /// The extension's origin, on a content script's context.
    #[serde(default)]
    pub origin: String,
    /// Which frame it belongs to.
    #[serde(default)]
    pub aux_data: AuxData,
}

/// The name of the relayed world the dev server makes for the extension served from `origin`. The
/// world has its page's origin, so only its name can tell whose it is.
pub fn relayed_world_name(origin: &str) -> String {
    format!("{RELAYED_WORLD_PREFIX}{}", origin.trim_end_matches('/'))
}

/// What every relayed world's name starts with, whichever extension it is for.
pub const RELAYED_WORLD_PREFIX: &str = "dev-relay ";

impl ExecutionContext {
    /// Whether this is an isolated world the extension's content scripts run in: the browser's
    /// own, or the one relayed to it after a reload. The browser's own is told by `origin` when
    /// known, which sets apart a copy the profile installed itself and holds across a rebuild that
    /// renames the extension, else by `extension_name`.
    pub fn is_content_script_of(&self, extension_name: &str, origin: Option<&str>) -> bool {
        let is_isolated = self.aux_data.kind.as_deref() == Some(ISOLATED_CONTEXT_KIND);
        let is_own = origin.map_or_else(
            || self.name == extension_name,
            |origin| origin.trim_end_matches('/') == self.origin.trim_end_matches('/'),
        );
        let is_relayed = origin.is_some_and(|origin| self.name == relayed_world_name(origin));
        is_isolated && (is_own || is_relayed)
    }
}

/// Where a context lives.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AuxData {
    /// Whether it is the frame's own (main world) context.
    pub is_default: bool,
    /// The frame.
    pub frame_id: Option<String>,
    /// `default`, `isolated` or `worker`.
    #[serde(rename = "type")]
    pub kind: Option<String>,
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::protocol::replies::*;
    use crate::error::Result;

    #[test]
    fn a_relayed_world_is_the_extensions_by_its_name_alone() {
        let origin = "chrome-extension://dev/";
        let context = |name: &str| ExecutionContext {
            id: 1,
            name: name.to_owned(),
            origin: "https://a.b".to_owned(),
            aux_data: AuxData {
                kind: Some(ISOLATED_CONTEXT_KIND.to_owned()),
                ..AuxData::default()
            },
        };
        let relayed = context(&relayed_world_name(origin));
        assert!(relayed.is_content_script_of("Name", Some(origin)));
        assert!(!relayed.is_content_script_of("Name", Some("chrome-extension://other/")));
        assert!(!context("Name").is_content_script_of("Name", Some(origin)));
    }

    #[test]
    fn replies_parse_with_unknown_fields() -> Result<()> {
        let reply: Incoming = serde_json::from_str(r#"{"id":4,"result":{},"sessionId":"s"}"#)?;
        assert_eq!(reply.id, Some(4));
        Ok(())
    }
}
