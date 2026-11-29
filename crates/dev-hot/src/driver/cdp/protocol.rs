//! The typed shape of CDP messages: the commands a session sends and the frames it reads back.
//! Chrome sends more than is read here, so unknown fields are ignored.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Result;

/// The event naming each execution context of a target.
pub const CONTEXT_CREATED_EVENT: &str = "Runtime.executionContextCreated";

const ISOLATED_CONTEXT_KIND: &str = "isolated";

/// The CDP commands sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Method {
    /// Evaluates an expression.
    #[serde(rename = "Runtime.evaluate")]
    RuntimeEvaluate,
    /// Reports the contexts, one event each, before it replies.
    #[serde(rename = "Runtime.enable")]
    RuntimeEnable,
    /// The frames of a target.
    #[serde(rename = "Page.getFrameTree")]
    PageGetFrameTree,
    /// Reloads a tab.
    #[serde(rename = "Page.reload")]
    PageReload,
    /// Takes a tab to an address.
    #[serde(rename = "Page.navigate")]
    PageNavigate,
    /// Every live object with a prototype, as an array.
    #[serde(rename = "Runtime.queryObjects")]
    RuntimeQueryObjects,
    /// Calls a function with a remote object as `this`.
    #[serde(rename = "Runtime.callFunctionOn")]
    RuntimeCallFunctionOn,
    /// Drops the handles of one object group.
    #[serde(rename = "Runtime.releaseObjectGroup")]
    RuntimeReleaseObjectGroup,
    /// The event listeners on a DOM object.
    #[serde(rename = "DOMDebugger.getEventListeners")]
    DomDebuggerGetEventListeners,
    /// Reports the page's lifecycle events.
    #[serde(rename = "Page.enable")]
    PageEnable,
    /// Runs a script as each new document of the target starts.
    #[serde(rename = "Page.addScriptToEvaluateOnNewDocument")]
    PageAddScriptToEvaluateOnNewDocument,
    /// Opens a page.
    #[serde(rename = "Target.createTarget")]
    TargetCreateTarget,
    /// Reports the page's network activity, which the cache is switched through.
    #[serde(rename = "Network.enable")]
    NetworkEnable,
    /// Turns the target's caches off or back on.
    #[serde(rename = "Network.setCacheDisabled")]
    NetworkSetCacheDisabled,
    /// Closes the browser.
    #[serde(rename = "Browser.close")]
    BrowserClose,
}

/// The parameters of `DOMDebugger.getEventListeners`.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventListenersParams<'request> {
    /// The object the listeners are on.
    pub object_id: &'request str,
}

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
}

/// The parameters of `Runtime.releaseObjectGroup`.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectGroupParams<'request> {
    /// The group.
    pub object_group: &'request str,
}

/// One argument of `Runtime.callFunctionOn`: a JSON value or a remote object.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallArgument {
    /// A plain value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    /// A remote object.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_id: Option<String>,
}

impl CallArgument {
    /// A plain value.
    pub fn value(value: impl Into<Value>) -> Self {
        Self {
            value: Some(value.into()),
            object_id: None,
        }
    }

    /// A remote object.
    pub const fn object(object_id: String) -> Self {
        Self {
            value: None,
            object_id: Some(object_id),
        }
    }
}

/// The parameters of `Runtime.queryObjects`.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryObjectsParams<'request> {
    /// The prototype the objects share.
    pub prototype_object_id: &'request str,
}

/// The parameters of `Runtime.callFunctionOn`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallFunctionParams<'request> {
    /// The object the function is called on.
    pub object_id: &'request str,
    /// The function's source.
    pub function_declaration: &'request str,
    /// What the function is called with.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<CallArgument>,
    /// Whether the result comes back as a value.
    #[serde(rename = "returnByValue")]
    pub should_return_by_value: bool,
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

/// The parameters of `Page.navigate`.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct NavigateParams<'request> {
    /// Where the tab goes.
    pub url: &'request str,
}

/// A command with no parameters.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct NoParams {}

/// The parameters of `Runtime.evaluate`.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluateParams<'request> {
    expression: &'request str,
    #[serde(rename = "awaitPromise")]
    is_awaiting_promise: bool,
    #[serde(rename = "returnByValue")]
    should_return_by_value: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    object_group: Option<&'request str>,
}

impl<'request> EvaluateParams<'request> {
    /// Evaluates in the target's own context, returning the value.
    pub const fn by_value(expression: &'request str) -> Self {
        Self {
            expression,
            is_awaiting_promise: false,
            should_return_by_value: true,
            context_id: None,
            object_group: None,
        }
    }

    /// Evaluates in the target's own context, returning a handle to the result.
    pub const fn by_reference(expression: &'request str) -> Self {
        Self {
            should_return_by_value: false,
            ..Self::by_value(expression)
        }
    }

    /// Evaluates in the target's own context, waiting on the promise it returns.
    pub const fn awaited(expression: &'request str) -> Self {
        Self {
            is_awaiting_promise: true,
            ..Self::by_value(expression)
        }
    }

    /// Evaluates in one frame's context, returning its value without waiting on a promise.
    pub const fn in_context(expression: &'request str, context_id: u64) -> Self {
        Self {
            context_id: Some(context_id),
            ..Self::by_value(expression)
        }
    }

    /// The same evaluation in one frame's context, when one is given.
    #[must_use]
    pub const fn within(self, context_id: Option<u64>) -> Self {
        Self { context_id, ..self }
    }

    /// The same evaluation, its handles kept in `object_group` until the group is released.
    #[must_use]
    pub const fn grouped(self, object_group: &'request str) -> Self {
        Self {
            object_group: Some(object_group),
            ..self
        }
    }
}

#[derive(Serialize)]
struct Command<'request, P> {
    id: u64,
    method: Method,
    #[serde(rename = "params")]
    parameters: &'request P,
}

/// The message text of one command.
pub fn encode_command<P: Serialize>(id: u64, method: Method, parameters: &P) -> Result<String> {
    Ok(serde_json::to_string(&Command {
        id,
        method,
        parameters,
    })?)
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
    format!("dev-relay {}", origin.trim_end_matches('/'))
}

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
    use serde_json::json;

    use crate::driver::cdp::protocol::*;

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
    fn commands_keep_their_wire_shape() -> Result<()> {
        const CONTEXT: u64 = 3;
        let parameters = EvaluateParams::in_context("1", CONTEXT);
        let sent = encode_command(2, Method::RuntimeEvaluate, &parameters)?;
        let expected = json!({"id":2,"method":"Runtime.evaluate",
            "params":{"expression":"1","awaitPromise":false,"returnByValue":true,"contextId":3}});
        assert_eq!(serde_json::from_str::<Value>(&sent)?, expected);
        Ok(())
    }

    #[test]
    fn replies_parse_with_unknown_fields() -> Result<()> {
        let reply: Incoming = serde_json::from_str(r#"{"id":4,"result":{},"sessionId":"s"}"#)?;
        assert_eq!(reply.id, Some(4));
        Ok(())
    }
}
