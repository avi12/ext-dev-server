//! The code the dev server puts in place: the relayed world's `chrome` shim and the background's
//! helpers that answer it.

use std::fmt::Write;

use serde::Serialize;
use serde_json::Value;

use crate::driver::cdp::supervisor::relay::REGISTRATION_EVENT;
use crate::driver::cdp::worker_hooks::WORKER_HOOKS;
use crate::error::Result;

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
pub(in crate::driver::cdp::supervisor) fn page_shim(
    id: &str,
    origin: &str,
    manifest: &Value,
) -> Result<String> {
    let config = serde_json::to_string(&ShimConfig {
        id,
        origin,
        manifest,
    })?;
    Ok(format!("{PAGE_SHIM}({config})"))
}

/// Defines the background's helpers, then follows `events` there.
pub(in crate::driver::cdp::supervisor) fn worker_prelude<'path>(
    events: impl IntoIterator<Item = &'path str>,
) -> Result<String> {
    let registration = serde_json::to_string(REGISTRATION_EVENT)?;
    // The hooks come before the events are followed, so the dev server's listeners pass through
    // them like the extension's
    let mut prelude = format!("{WORKER_HELPERS}({registration});{WORKER_HOOKS}");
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

#[cfg(test)]
mod tests {
    use crate::driver::cdp::supervisor::relay::shim::*;
    use crate::driver::cdp::supervisor::relay::PERMISSION_EVENTS;

    #[test]
    fn the_prelude_follows_each_event_once() -> Result<()> {
        let prelude = worker_prelude(PERMISSION_EVENTS)?;
        assert!(prelude.starts_with(WORKER_HELPERS));
        assert!(prelude.contains(WORKER_HOOKS));
        assert!(prelude.ends_with(r#"__devRelayListen("permissions.onRemoved");"#));
        Ok(())
    }
}
