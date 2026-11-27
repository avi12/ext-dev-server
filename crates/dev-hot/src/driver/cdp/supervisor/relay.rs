//! The extension APIs of a content script whose own world can't reach the extension: one the
//! extension never ran in (its host access was granted after the page loaded), or one a reload cut
//! off. The dev server makes the browser's own isolated world for the frame, and its `chrome` (and
//! `browser`) hands every call to the dev server over a binding; the dev server runs the call in
//! the extension's background and answers. Event listeners are added there once per event and
//! their calls sent back to every relayed world. Everything is the extension's own state: storage,
//! permissions and the rest are read and written by the extension itself.

use std::fmt::Write;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::protocol::{BindingCalled, EvaluationReply};
use super::{reconcile, Relay, Shared};
use crate::error::{Error, Result};

/// What a relayed world calls with its requests.
pub(super) const PAGE_BINDING: &str = "__devRelay";
/// What the background calls with the events relayed worlds listen to.
pub(super) const WORKER_BINDING: &str = "__devRelayEvent";
/// The events the dev server itself follows, to keep each frame's scripts in line with the
/// extension's host access.
pub(super) const PERMISSION_EVENTS: [&str; 2] = ["permissions.onAdded", "permissions.onRemoved"];
/// What the background reports once the extension's own call has changed the content scripts it
/// registers at runtime; no extension event carries it.
const REGISTRATION_EVENT: &str = "scripting.registrationChanged";

/// Defines the calls the dev server makes into the background, called with the event a change of
/// the registered content scripts is reported as. It returns `true` once defined.
const WORKER_HELPERS: &str = r#"(registrationEvent => {
  if (globalThis.__devRelayCall) return true;
  const resolve = path => {
    let parent = globalThis.chrome;
    let value = parent;
    for (const key of path.split(".")) {
      parent = value;
      value = value?.[key];
    }
    return [parent, value];
  };
  globalThis.__devRelayCall = async (path, args) => {
    const [parent, target] = resolve(path);
    if (typeof target !== "function") throw new Error(`chrome.${path} is not a function`);
    return await target.apply(parent, args);
  };
  // The extension's calls that change its registered content scripts report once they settle
  const scripting = globalThis.chrome?.scripting;
  const announce = () => __devRelayEvent(JSON.stringify({ path: registrationEvent, args: [] }));
  for (const name of ["registerContentScripts", "updateContentScripts", "unregisterContentScripts"]) {
    const original = scripting?.[name];
    if (typeof original !== "function") continue;
    scripting[name] = function (...args) {
      const callback = typeof args.at(-1) === "function" ? args.pop() : null;
      const outcome = original.apply(this, args);
      outcome.then(announce, () => {});
      return callback ? outcome.then(callback) : outcome;
    };
  }
  const listening = new Set();
  globalThis.__devRelayListen = path => {
    if (listening.has(path)) return;
    listening.add(path);
    resolve(path)[1]?.addListener((...args) => __devRelayEvent(JSON.stringify({ path, args })));
  };
  return true;
})"#;

/// The relayed world's `chrome`, filled with what the extension's own world reads synchronously.
const PAGE_SHIM: &str = r#"(config => {
  const waiting = new Map();
  const listeners = new Map();
  let next = 0;
  const send = message => __devRelay(JSON.stringify(message));
  globalThis.__devRelayAnswer = (id, error, value) => {
    const call = waiting.get(id);
    waiting.delete(id);
    if (!call) return;
    if (error === null) call.resolve(value);
    else call.reject(new Error(error));
  };
  globalThis.__devRelayEmit = (path, args) => {
    for (const listener of listeners.get(path) ?? []) listener(...args);
  };
  // Before a newer copy of the scripts starts here, the older one's listeners go
  globalThis.__devRelayReset = () => listeners.clear();
  const call = (path, args) => new Promise((resolve, reject) => {
    const id = ++next;
    waiting.set(id, { resolve, reject });
    send({ kind: "call", id, path, args });
  });
  const event = path => ({
    addListener(listener) {
      if (!listeners.has(path)) {
        listeners.set(path, new Set());
        send({ kind: "listen", path });
      }
      listeners.get(path).add(listener);
    },
    removeListener: listener => listeners.get(path)?.delete(listener),
    hasListener: listener => listeners.get(path)?.has(listener) ?? false,
    hasListeners: () => (listeners.get(path)?.size ?? 0) > 0
  });
  const fixed = {
    "runtime.id": () => config.id,
    "runtime.getManifest": () => () => structuredClone(config.manifest),
    "runtime.getURL": () => path => config.origin + String(path).replace(/^\//, ""),
    "runtime.lastError": () => undefined,
    "i18n.getUILanguage": () => () => navigator.language
  };
  const isEvent = key => /^on[A-Z]/.test(key);
  const namespace = path => new Proxy(function () {}, {
    get(_, key) {
      // Not a thenable, so awaiting a namespace doesn't call it
      if (typeof key === "symbol" || key === "then") return undefined;
      const full = path ? `${path}.${key}` : key;
      if (full in fixed) return fixed[full]();
      return isEvent(key) ? event(full) : namespace(full);
    },
    apply(_, __, args) {
      const callback = typeof args.at(-1) === "function" ? args.pop() : null;
      const promise = call(path, args);
      if (!callback) return promise;
      promise.then(callback, () => callback());
    }
  });
  globalThis.chrome = namespace("");
  globalThis.browser = globalThis.chrome;
})"#;

/// What the shim reads synchronously.
#[derive(Serialize)]
struct ShimConfig<'config> {
    id: &'config str,
    origin: &'config str,
    manifest: &'config Value,
}

/// The shim for the extension served from `origin`, its manifest as the extension reads it.
pub(super) fn page_shim(id: &str, origin: &str, manifest: &Value) -> Result<String> {
    let config = serde_json::to_string(&ShimConfig {
        id,
        origin,
        manifest,
    })?;
    Ok(format!("{PAGE_SHIM}({config})"))
}

/// Defines the background's helpers, then follows `events` there.
pub(super) fn worker_prelude<'path>(
    events: impl IntoIterator<Item = &'path str>,
) -> Result<String> {
    let registration = serde_json::to_string(REGISTRATION_EVENT)?;
    let mut prelude = format!("{WORKER_HELPERS}({registration});");
    for path in events {
        // Writing into a String cannot fail
        write!(
            prelude,
            "__devRelayListen({});",
            serde_json::to_string(path)?
        )
        .ok();
    }
    Ok(prelude)
}

/// Whether `path` names an extension API member: dot-separated identifiers, nothing else, since it
/// is written into the background's code.
fn is_api_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('.').all(|key| {
            let mut chars = key.chars();
            chars
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic())
                && chars.all(|letter| letter.is_ascii_alphanumeric() || letter == '_')
        })
}

/// One request of a relayed world.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(super) enum Request {
    /// An API call, answered by its id.
    Call {
        id: u64,
        path: String,
        #[serde(default)]
        args: Vec<Value>,
    },
    /// The first listener of an event.
    Listen { path: String },
}

impl Request {
    /// Reads a request, refusing a path that isn't an API member.
    pub(super) fn parse(payload: &str) -> Result<Self> {
        let request: Self = serde_json::from_str(payload)?;
        let (Self::Call { path, .. } | Self::Listen { path }) = &request;
        if !is_api_path(path) {
            return Err(Error::Protocol(format!("not an extension API: {path}")));
        }
        Ok(request)
    }
}

/// The background-side expression of an API call.
pub(super) fn call_expression(path: &str, args: &[Value]) -> Result<String> {
    Ok(format!(
        "__devRelayCall({}, {})",
        serde_json::to_string(path)?,
        serde_json::to_string(args)?
    ))
}

/// The background-side expression that follows an event.
pub(super) fn listen_expression(path: &str) -> Result<String> {
    Ok(format!(
        "__devRelayListen({})",
        serde_json::to_string(path)?
    ))
}

/// The relayed-world expression that answers call `id`.
pub(super) fn answer_expression(
    id: u64,
    outcome: &std::result::Result<Value, String>,
) -> Result<String> {
    let (error, value) = match outcome {
        Ok(value) => (Value::Null, value.clone()),
        Err(message) => (Value::from(message.as_str()), Value::Null),
    };
    Ok(format!(
        "globalThis.__devRelayAnswer?.({id}, {}, {})",
        serde_json::to_string(&error)?,
        serde_json::to_string(&value)?
    ))
}

/// An event the background relays.
#[derive(Debug, Deserialize)]
pub(super) struct Relayed {
    pub(super) path: String,
    #[serde(default)]
    pub(super) args: Vec<Value>,
}

/// The relayed-world expression that hands it an event.
pub(super) fn emit_expression(event: &Relayed) -> Result<String> {
    Ok(format!(
        "globalThis.__devRelayEmit?.({}, {})",
        serde_json::to_string(&event.path)?,
        serde_json::to_string(&event.args)?
    ))
}

/// Drops the listeners a stopped copy left in a relayed world's `chrome`.
pub(super) const RESET_EXPRESSION: &str = "globalThis.__devRelayReset?.()";

/// How long a sleeping background may take to start.
const WORKER_START_TIMEOUT: Duration = Duration::from_secs(5);

/// The background's session, starting it first when it sleeps.
pub(super) async fn worker(shared: &Shared) -> Result<String> {
    let (waiter, started) = oneshot::channel();
    let page = {
        let mut state = shared.state();
        if let Some(worker) = state.worker.clone().filter(|_| state.is_worker_ready) {
            return Ok(worker);
        }
        state.worker_waiters.push(waiter);
        // A worker that is starting only needs waiting for
        state
            .documents
            .keys()
            .next()
            .cloned()
            .filter(|_| state.worker.is_none())
    };
    // Any page may start an extension's worker
    if let Some(page) = page {
        shared.notify(&page, "ServiceWorker.enable", &json!({}));
        let scope = json!({ "scopeURL": shared.extension.origin });
        shared.notify(&page, "ServiceWorker.startWorker", &scope);
    }
    timeout(WORKER_START_TIMEOUT, started)
        .await
        .map_err(|_elapsed| Error::Timeout("the background to start"))?
        .map_err(|_closed| Error::Protocol("the background did not start".to_owned()))
}

/// Evaluates `expression` in the background, after its helpers, waiting on its promise.
pub(super) async fn in_worker(
    shared: &Shared,
    expression: &str,
) -> Result<std::result::Result<Value, String>> {
    let session = worker(shared).await?;
    // A worker that started before the dev server joined follows its events from the first call
    let events = shared.state().events.clone();
    let followed = events.iter().map(String::as_str).chain(PERMISSION_EVENTS);
    let prelude = worker_prelude(followed)?;
    let params = json!({
        "expression": format!("{prelude}{expression}"),
        "awaitPromise": true,
        "returnByValue": true,
    });
    let reply = shared.call(&session, "Runtime.evaluate", params).await?;
    let reply: EvaluationReply = serde_json::from_value(reply)?;
    Ok(reply.outcome())
}

async fn answer_call(shared: &Shared, relay: &Relay, id: u64, path: &str, args: &[Value]) {
    let outcome = match call_expression(path, args) {
        Ok(expression) => in_worker(shared, &expression)
            .await
            .unwrap_or_else(|error| Err(error.to_string())),
        Err(error) => Err(error.to_string()),
    };
    match answer_expression(id, &outcome) {
        Ok(expression) => {
            let params = json!({ "expression": expression, "contextId": relay.context_id });
            shared.notify(&relay.session, "Runtime.evaluate", &params);
        }
        Err(error) => tracing::warn!("a relayed call went unanswered: {error}"),
    }
}

async fn follow(shared: Arc<Shared>, path: String) {
    let outcome = match listen_expression(&path) {
        Ok(expression) => in_worker(&shared, &expression).await,
        Err(error) => Err(error),
    };
    if let Err(error) = outcome {
        tracing::warn!("chrome.{path} is not relayed: {error}");
    }
}

/// Hands every relayed world one of the background's events.
fn emit(shared: &Shared, event: &Relayed) -> Result<()> {
    let expression = emit_expression(event)?;
    let relays = shared.state().relays.clone();
    for relay in relays {
        let params = json!({ "expression": expression, "contextId": relay.context_id });
        shared.notify(&relay.session, "Runtime.evaluate", &params);
    }
    Ok(())
}

/// A relayed world's request, or one of the background's events.
pub(super) fn on_binding_called(shared: &Arc<Shared>, session: &str, called: BindingCalled) {
    let BindingCalled {
        name,
        payload,
        execution_context_id,
    } = called;
    if name == WORKER_BINDING {
        let outcome = serde_json::from_str::<Relayed>(&payload)
            .map_err(Error::from)
            .and_then(|event| {
                if event.path == REGISTRATION_EVENT {
                    tokio::spawn(reconcile::run(
                        Arc::clone(shared),
                        "the extension's registered content scripts changed",
                    ));
                    return Ok(());
                }
                if PERMISSION_EVENTS.contains(&event.path.as_str()) {
                    tokio::spawn(reconcile::run(
                        Arc::clone(shared),
                        "the extension's host access changed",
                    ));
                }
                emit(shared, &event)
            });
        if let Err(error) = outcome {
            tracing::debug!("a background event was not relayed: {error}");
        }
        return;
    }
    let relay = shared
        .state()
        .relays
        .iter()
        .find(|relay| relay.session == *session && relay.context_id == execution_context_id)
        .cloned();
    let Some(relay) = relay.filter(|_| name == PAGE_BINDING) else {
        return;
    };
    match Request::parse(&payload) {
        Ok(Request::Call { id, path, args }) => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move { answer_call(&shared, &relay, id, &path, &args).await });
        }
        Ok(Request::Listen { path }) => {
            let is_new = shared.state().events.insert(path.clone());
            if is_new {
                tokio::spawn(follow(Arc::clone(shared), path));
            }
        }
        Err(error) => tracing::warn!("a relayed request was refused: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::cdp::supervisor::relay::*;

    #[test]
    fn only_api_paths_are_relayed() {
        assert!(Request::parse(
            r#"{"kind":"call","id":1,"path":"storage.local.get","args":[null]}"#
        )
        .is_ok());
        for path in [
            "",
            "storage..get",
            "storage.local.get(1)",
            "a;alert(1)",
            "1x",
        ] {
            let payload = json!({"kind": "listen", "path": path}).to_string();
            assert!(Request::parse(&payload).is_err(), "{path} was accepted");
        }
    }

    #[test]
    fn answers_carry_either_a_value_or_an_error() -> Result<()> {
        assert_eq!(
            answer_expression(2, &Ok(json!({"a": 1})))?,
            r#"globalThis.__devRelayAnswer?.(2, null, {"a":1})"#
        );
        assert_eq!(
            answer_expression(3, &Err("no".to_owned()))?,
            r#"globalThis.__devRelayAnswer?.(3, "no", null)"#
        );
        Ok(())
    }

    #[test]
    fn the_prelude_follows_each_event_once() -> Result<()> {
        let prelude = worker_prelude(PERMISSION_EVENTS)?;
        assert!(prelude.starts_with(WORKER_HELPERS));
        assert!(prelude.ends_with(r#"__devRelayListen("permissions.onRemoved");"#));
        Ok(())
    }
}
