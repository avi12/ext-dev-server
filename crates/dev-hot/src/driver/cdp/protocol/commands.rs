//! The commands a session sends, and how one is written on the wire.

use serde::Serialize;
use serde_json::Value;

use crate::error::Result;

/// The CDP commands sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Method {
    /// Evaluates an expression.
    #[serde(rename = "Runtime.evaluate")]
    RuntimeEvaluate,
    /// Parses a script without running it.
    #[serde(rename = "Runtime.compileScript")]
    RuntimeCompileScript,
    /// The `let`, `const` and `class` names of the global scope.
    #[serde(rename = "Runtime.globalLexicalScopeNames")]
    RuntimeGlobalLexicalScopeNames,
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
    /// Reports each script the target has parsed, one event each, before it replies.
    #[serde(rename = "Debugger.enable")]
    DebuggerEnable,
    /// The text of one parsed script.
    #[serde(rename = "Debugger.getScriptSource")]
    DebuggerGetScriptSource,
}

/// The parameters of `DOMDebugger.getEventListeners`.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventListenersParams<'request> {
    /// The object the listeners are on.
    pub object_id: &'request str,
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

/// The parameters of `Runtime.compileScript`.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompileScriptParams<'request> {
    /// The script.
    pub expression: &'request str,
    /// The URL it would run from.
    #[serde(rename = "sourceURL")]
    pub source_url: &'request str,
    /// Whether the compiled script is kept for running.
    #[serde(rename = "persistScript")]
    pub should_persist_script: bool,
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

/// The parameters of `Page.navigate`.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct NavigateParams<'request> {
    /// Where the tab goes.
    pub url: &'request str,
}

/// The parameters of `Debugger.getScriptSource`.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptSourceParams<'request> {
    /// The script, as its parse event named it.
    pub script_id: &'request str,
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::cdp::protocol::commands::*;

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
}
