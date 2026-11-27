//! One CDP session: a WebSocket to one target, request/reply correlation by command id, and the
//! evaluations the reloads run in it.

pub(in crate::driver::cdp) mod frames;
mod pages;
pub(in crate::driver::cdp) mod tracking;
mod worker;

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{Error as WebSocketError, Message};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use self::worker::REMOVE_LISTENERS_FUNCTION;
use crate::driver::cdp::protocol::{
    encode_command, CallArgument, CallFunctionParams, ContextCreated, EvaluateParams,
    EventListeners, EventListenersParams, ExecutionContext, FrameTree, FrameTreeResult, Incoming,
    Method, NoParams, ObjectGroupParams, QueriedObjects, QueryObjectsParams, RemoteObject,
    CONTEXT_CREATED_EVENT,
};
use crate::driver::net::within;
use crate::error::{Error, Result};
use crate::refresh::PageRefresh;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// True in a content script context that still reaches its extension.
const LINKED_CHECK: &str = "Boolean(globalThis.chrome?.runtime?.id)";
const FUNCTION_PROTOTYPE: &str = "Function.prototype";
const RELAY_RESET: &str = "globalThis.__devRelayReset?.()";
/// Each scan of a page's heap takes seconds, so the fallback looks for the common observer alone.
const OBSERVER_PROTOTYPES: [&str; 1] = ["MutationObserver.prototype"];
const DISCONNECT_FUNCTION: &str =
    "function () { for (const observer of this) observer.disconnect(); return this.length; }";
/// Where a content script listens for the page and the other world.
const DOM_LISTENER_TARGETS: [&str; 2] = ["window", "document"];
/// Holds the handles one swap needs, released when it is done.
const SWAP_OBJECT_GROUP: &str = "dev-server-swap";
const REMOVE_EVENT_LISTENER_FUNCTION: &str =
    "function (type, listener, capture) { this.removeEventListener(type, listener, capture); }";

/// The part of an evaluation's reply this client reads.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Outcome {
    #[serde(default)]
    result: RemoteObject,
    /// Present only when the expression threw; printed as Chrome sent it.
    exception_details: Option<Value>,
}

impl Outcome {
    /// The result of `reply`; a thrown exception is an error.
    fn checked(reply: Value) -> Result<RemoteObject> {
        let Self {
            result,
            exception_details,
        } = serde_json::from_value(reply)?;
        if let Some(details) = exception_details {
            return Err(Error::Protocol(format!("evaluation threw: {details}")));
        }
        Ok(result)
    }
}

/// One CDP session: a WebSocket to one target, a command counter and the contexts reported so far.
pub(super) struct Session {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    contexts: Vec<ExecutionContext>,
}

/// The ids of the frames in `tree` whose document the content scripts run on.
fn matching_frames(tree: FrameTree, refresh: &PageRefresh) -> Vec<String> {
    let mut pending = vec![tree];
    let mut ids = Vec::new();
    while let Some(FrameTree {
        frame,
        child_frames,
    }) = pending.pop()
    {
        if refresh.is_matching(&frame.url) {
            ids.push(frame.id);
        }
        pending.extend(child_frames);
    }
    ids
}

/// One frame's contexts: its own, and this extension's content scripts' when there is one.
struct FrameContexts {
    page: u64,
    isolated: Option<u64>,
}

fn frame_contexts(
    contexts: &[ExecutionContext],
    frame: &str,
    extension_name: &str,
) -> Option<FrameContexts> {
    let of_frame = || {
        contexts
            .iter()
            .filter(|context| context.aux_data.frame_id.as_deref() == Some(frame))
    };
    let page = of_frame().find(|context| context.aux_data.is_default)?.id;
    // A context created later is listed beside an orphaned one, and is the one to use
    let isolated = of_frame()
        .filter(|context| context.is_content_script_of(extension_name))
        .map(|context| context.id)
        .max();
    Some(FrameContexts { page, isolated })
}

impl Session {
    pub(super) async fn open(url: &str) -> Result<Self> {
        let (socket, _response) = within(
            CONNECT_TIMEOUT,
            "the CDP WebSocket handshake",
            connect_async(url),
        )
        .await?;
        Ok(Self {
            socket,
            next_id: 1,
            contexts: Vec::new(),
        })
    }

    pub(super) async fn close(mut self) {
        self.socket.close(None).await.ok();
    }

    async fn call<P: Serialize + Sync>(&mut self, method: Method, parameters: &P) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = encode_command(id, method, parameters)?;
        within(
            REPLY_TIMEOUT,
            "sending a CDP command",
            self.socket.send(Message::text(payload)),
        )
        .await?;
        within(REPLY_TIMEOUT, "a CDP reply", self.reply_to(id)).await
    }

    fn remember_context(&mut self, event: Incoming) {
        let is_context_event = event.method.as_deref() == Some(CONTEXT_CREATED_EVENT);
        let Some(params) = event.params.filter(|_| is_context_event) else {
            return;
        };
        if let Ok(ContextCreated { context }) = serde_json::from_value(params) {
            self.contexts.push(context);
        }
    }

    async fn reply_to(&mut self, id: u64) -> Result<Value> {
        while let Some(frame) = self.socket.next().await {
            let Message::Text(text) = frame? else {
                continue;
            };
            let reply: Incoming = serde_json::from_str(text.as_str())?;
            let is_other_reply = reply.id != Some(id);
            if is_other_reply {
                self.remember_context(reply);
                continue;
            }
            if let Some(error) = reply.error {
                return Err(Error::Protocol(format!("CDP error: {error}")));
            }
            return Ok(reply.result.unwrap_or(Value::Null));
        }
        Err(WebSocketError::ConnectionClosed.into())
    }

    /// One evaluation's result; a thrown exception is an error.
    async fn evaluated(&mut self, parameters: &EvaluateParams<'_>) -> Result<RemoteObject> {
        Outcome::checked(self.call(Method::RuntimeEvaluate, parameters).await?)
    }

    /// Calls `function` with the array of every live function of a context (the target's own
    /// when none is given) as `this`; returns what it returned.
    async fn call_on_functions(
        &mut self,
        function: &str,
        context_id: Option<u64>,
    ) -> Result<Option<Value>> {
        self.call_on_instances(FUNCTION_PROTOTYPE, function, context_id)
            .await
    }

    /// Calls `function` with the array of every live object of a context whose prototype
    /// `prototype` evaluates to; returns what it returned.
    async fn call_on_instances(
        &mut self,
        prototype: &str,
        function: &str,
        context_id: Option<u64>,
    ) -> Result<Option<Value>> {
        let missing = || Error::Protocol("the target handed back no object".to_owned());
        let prototype = EvaluateParams::by_reference(prototype).within(context_id);
        let prototype = self.evaluated(&prototype).await?;
        let query = QueryObjectsParams {
            prototype_object_id: &prototype.object_id.ok_or_else(missing)?,
        };
        let reply = self.call(Method::RuntimeQueryObjects, &query).await?;
        let QueriedObjects { objects } = serde_json::from_value(reply)?;
        let call = CallFunctionParams {
            object_id: &objects.object_id.ok_or_else(missing)?,
            function_declaration: function,
            arguments: Vec::new(),
            should_return_by_value: true,
        };
        let reply = self.call(Method::RuntimeCallFunctionOn, &call).await?;
        Ok(Outcome::checked(reply)?.value)
    }

    /// Shuts down the content script copy running in an isolated context before a new one starts
    /// there: its extension event listeners, and the listeners it put on the window and document.
    /// The debugger lists a DOM object's listeners of the queried world alone, so the page's own and
    /// other extensions' are never touched.
    async fn remove_isolated_listeners(&mut self, context_id: u64, is_linked: bool) -> Result<()> {
        if is_linked {
            self.call_on_functions(REMOVE_LISTENERS_FUNCTION, Some(context_id))
                .await?;
        }
        for target in DOM_LISTENER_TARGETS {
            let evaluation = EvaluateParams::by_reference(target)
                .within(Some(context_id))
                .grouped(SWAP_OBJECT_GROUP);
            let Some(object_id) = self.evaluated(&evaluation).await?.object_id else {
                continue;
            };
            let query = EventListenersParams {
                object_id: &object_id,
            };
            let reply = self
                .call(Method::DomDebuggerGetEventListeners, &query)
                .await?;
            let EventListeners { listeners } = serde_json::from_value(reply)?;
            for listener in listeners {
                let Some(handler) = listener.handler.and_then(|handler| handler.object_id) else {
                    continue;
                };
                let removal = CallFunctionParams {
                    object_id: &object_id,
                    function_declaration: REMOVE_EVENT_LISTENER_FUNCTION,
                    arguments: vec![
                        CallArgument::value(listener.kind),
                        CallArgument::object(handler),
                        CallArgument::value(listener.is_capture),
                    ],
                    should_return_by_value: true,
                };
                self.call(Method::RuntimeCallFunctionOn, &removal).await?;
            }
        }
        // A world's observers inherit from that world's own prototypes, so these are its alone
        for prototype in OBSERVER_PROTOTYPES {
            self.call_on_instances(prototype, DISCONNECT_FUNCTION, Some(context_id))
                .await?;
        }
        let release = ObjectGroupParams {
            object_group: SWAP_OBJECT_GROUP,
        };
        self.call(Method::RuntimeReleaseObjectGroup, &release)
            .await?;
        Ok(())
    }

    /// The value of `expression` in one context; a thrown exception is logged and yields nothing.
    async fn value_in(&mut self, expression: &str, context_id: u64) -> Result<Option<Value>> {
        let parameters = EvaluateParams::in_context(expression, context_id);
        match self.evaluated(&parameters).await {
            Ok(result) => Ok(result.value),
            Err(Error::Protocol(thrown)) => {
                tracing::warn!("a swapped script threw: {thrown}");
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Hands one frame the scripts of both its worlds, unless its document already has them.
    async fn swap_frame(&mut self, frame: &FrameContexts, refresh: &PageRefresh) -> Result<bool> {
        let stale = self
            .value_in(&refresh.is_stale_expression(), frame.page)
            .await?;
        if stale != Some(Value::Bool(true)) {
            return Ok(false);
        }
        self.value_in(&refresh.style_expression, frame.page).await?;
        for script in &refresh.page_scripts {
            self.value_in(&script.source, frame.page).await?;
        }
        let isolated = frame
            .isolated
            .filter(|_| !refresh.isolated_scripts.is_empty());
        if let Some(isolated) = isolated {
            // A reload cuts a tab's context off from the extension, where a new copy would only
            // retire the one still serving the page and then fail
            let is_linked = self.value_in(LINKED_CHECK, isolated).await?;
            if is_linked == Some(Value::Bool(true)) {
                self.release_world(isolated, true).await?;
                // A relayed world keeps its event listeners in its own `chrome`
                self.value_in(RELAY_RESET, isolated).await?;
                self.value_in(tracking::TRACKER, isolated).await?;
                for script in &refresh.isolated_scripts {
                    self.value_in(&script.source, isolated).await?;
                }
            }
        }
        self.value_in(&refresh.mark_expression(), frame.page)
            .await?;
        Ok(true)
    }

    /// `Runtime.enable` replays one event per existing context before it replies, so the list is
    /// complete by then. CDP evaluates in a frame's own context regardless of the page's CSP.
    async fn refresh_frames(
        &mut self,
        refresh: &PageRefresh,
        extension_name: &str,
    ) -> Result<bool> {
        let result = self.call(Method::PageGetFrameTree, &NoParams {}).await?;
        let FrameTreeResult { frame_tree } = serde_json::from_value(result)?;
        let frames = matching_frames(frame_tree, refresh);
        self.call(Method::RuntimeEnable, &NoParams {}).await?;
        let targets: Vec<FrameContexts> = frames
            .iter()
            .filter_map(|frame| frame_contexts(&self.contexts, frame, extension_name))
            .collect();
        let mut is_swapped = false;
        for frame in &targets {
            is_swapped |= self.swap_frame(frame, refresh).await?;
        }
        Ok(is_swapped)
    }

    /// Hands the rebuilt scripts to every matching frame of the target at `url` that lacks them;
    /// tells whether any was handed them.
    pub(super) async fn refresh(
        url: &str,
        refresh: &PageRefresh,
        extension_name: &str,
    ) -> Result<bool> {
        let mut session = Self::open(url).await?;
        let outcome = session.refresh_frames(refresh, extension_name).await;
        session.close().await;
        outcome
    }
}
