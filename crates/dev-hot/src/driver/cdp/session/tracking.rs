//! What a content script copy the dev server starts leaves running, recorded as it goes: its window
//! and document listeners, observers, timers and extension event listeners. Each world has its own
//! prototypes and its own `setTimeout`, so the record holds this world's alone, and shutting the
//! copy down is one call instead of a scan of the page's whole heap (seconds on `YouTube`). A world
//! the extension started itself has no record, so the scan stays as the fallback.

use serde_json::Value;

use crate::driver::cdp::session::Session;
use crate::error::Result;

/// Starts the record in a world, first shutting down what an earlier record holds. Runs before the
/// copy's own code.
pub(in crate::driver::cdp) const TRACKER: &str = r#"(() => {
  globalThis.__devTracked?.release();
  const safely = step => {
    try {
      step();
    } catch {}
  };
  const undo = new Set();
  const record = step => {
    undo.add(step);
    return step;
  };
  const wrap = (owner, key, around) => {
    const original = owner?.[key];
    if (typeof original !== "function") return;
    owner[key] = function (...args) {
      return around.call(this, original, args);
    };
  };
  const listening = new Map();
  wrap(EventTarget.prototype, "addEventListener", function (original, [type, listener, options]) {
    const capture = typeof options === "boolean" ? options : Boolean(options?.capture);
    const key = `${type}:${capture}`;
    const target = this;
    const step = record(() => EventTarget.prototype.removeEventListener.call(target, type, listener, capture));
    if (!listening.has(listener)) listening.set(listener, new Map());
    listening.get(listener).set(key, step);
    return original.call(this, type, listener, options);
  });
  wrap(EventTarget.prototype, "removeEventListener", function (original, [type, listener, options]) {
    const capture = typeof options === "boolean" ? options : Boolean(options?.capture);
    const step = listening.get(listener)?.get(`${type}:${capture}`);
    if (step) undo.delete(step);
    return original.call(this, type, listener, options);
  });
  for (const name of ["MutationObserver", "ResizeObserver", "IntersectionObserver"]) {
    const Observer = globalThis[name];
    if (typeof Observer !== "function") continue;
    globalThis[name] = class extends Observer {
      constructor(...args) {
        super(...args);
        record(() => this.disconnect());
      }
    };
  }
  const timer = (start, clear, isRepeating) => wrap(globalThis, start, function (original, [callback, ...rest]) {
    let step;
    const run = typeof callback === "function" && !isRepeating
      ? (...args) => {
        undo.delete(step);
        return callback(...args);
      }
      : callback;
    const id = original.call(this, run, ...rest);
    step = record(() => globalThis[clear](id));
    return id;
  });
  timer("setTimeout", "clearTimeout", false);
  timer("setInterval", "clearInterval", true);
  const api = globalThis.chrome;
  const read = getter => {
    try {
      return getter();
    } catch {
      return undefined;
    }
  };
  const namespaces = read(() => Object.values(api ?? {}).concat(Object.values(api?.storage ?? {}))) ?? [];
  for (const namespace of namespaces) {
    for (const [name, event] of read(() => Object.entries(namespace ?? {})) ?? []) {
      if (!name.startsWith("on") || typeof read(() => event?.addListener) !== "function") continue;
      wrap(event, "addListener", function (original, [listener, ...rest]) {
        const target = this;
        record(() => target.removeListener(listener));
        return original.call(this, listener, ...rest);
      });
    }
  }
  globalThis.__devTracked = {
    release() {
      for (const step of [...undo]) safely(step);
      undo.clear();
      listening.clear();
    }
  };
})()"#;

/// True, after shutting the record's copy down, in a world that keeps a record.
const RELEASE: &str = "globalThis.__devTracked ? (globalThis.__devTracked.release(), true) : false";

impl Session {
    /// Shuts down what the copy running in an isolated context left running: from its record when
    /// it keeps one, else by scanning for it; `is_linked` tells whether its extension APIs still
    /// work and so hold listeners worth removing.
    pub(in crate::driver::cdp) async fn release_world(
        &mut self,
        context_id: u64,
        is_linked: bool,
    ) -> Result<()> {
        let is_recorded = self.value_in(RELEASE, context_id).await? == Some(Value::Bool(true));
        if is_recorded {
            return Ok(());
        }
        self.remove_isolated_listeners(context_id, is_linked).await
    }
}
