//! The relayed world's `chrome`.

/// The relayed world's `chrome`, called with its config, [`I18N_FACTORY`] and [`DISPATCH`]. What
/// the extension's own world reads synchronously is filled in (`i18n` from the build's messages);
/// every other call goes to the background over the binding. Messages and ports to the background
/// and the messages it sends the tab cross the binding too, and `runtime.onMessage` hears only
/// those, as a content script's does.
///
/// [`I18N_FACTORY`]: crate::extension::refresh::I18N_FACTORY
/// [`DISPATCH`]: super::dispatch::DISPATCH
pub(super) const PAGE_SHIM: &str = r#"((config, makeI18n, dispatch) => {
  globalThis.__devRelayServer = { pid: config.server };
  const waiting = new Map();
  const listeners = new Map();
  const ports = new Map();
  const i18n = makeI18n(config.locales, config.manifest.default_locale, config.locale, config.id);
  let next = 0;
  let nextPort = 0;
  let lastError;
  const send = message => __devRelay(JSON.stringify(message));
  const request = body => new Promise((resolve, reject) => {
    const id = ++next;
    waiting.set(id, { resolve, reject });
    send({ ...body, id });
  });
  const withCallback = (promise, callback) => {
    if (!callback) return promise;
    promise.then(callback, error => {
      lastError = { message: error.message };
      try {
        callback();
      } finally {
        lastError = undefined;
      }
    });
  };
  globalThis.__devRelayAnswer = (id, error, value) => {
    const call = waiting.get(id);
    waiting.delete(id);
    if (!call) return;
    if (error === null) call.resolve(value ?? undefined);
    else call.reject(new Error(error));
  };
  const localEvent = () => {
    const set = new Set();
    return {
      set,
      addListener: listener => set.add(listener),
      removeListener: listener => set.delete(listener),
      hasListener: listener => set.has(listener),
      hasListeners: () => set.size > 0
    };
  };
  const onMessage = localEvent();
  const onConnect = localEvent();
  const makePort = (key, name, sender) => {
    const port = { name, sender, onMessage: localEvent(), onDisconnect: localEvent() };
    let isOpen = true;
    // The requests reach the background in any order, so each is numbered after the connect
    let sequence = 0;
    const close = () => {
      if (!isOpen) return false;
      isOpen = false;
      ports.delete(key);
      return true;
    };
    port.postMessage = message => {
      if (!isOpen) throw new Error("Attempting to use a disconnected port object");
      send({ kind: "portMessage", port: key, seq: ++sequence, message });
    };
    port.disconnect = () => {
      if (close()) send({ kind: "portDisconnect", port: key, seq: ++sequence });
    };
    ports.set(key, {
      deliver: message => port.onMessage.set.forEach(listener => listener(message, port)),
      end: () => close() && port.onDisconnect.set.forEach(listener => listener(port))
    });
    return port;
  };
  const sendMessage = (...args) => {
    const callback = typeof args.at(-1) === "function" ? args.pop() : null;
    // (extensionId?, message, options?): an id is a string or nothing ahead of the message
    const isIdFirst = args.length > 1 && (typeof args[0] === "string" || args[0] == null);
    const message = isIdFirst ? args[1] : args[0];
    return withCallback(request({ kind: "message", message, url: location.href }), callback);
  };
  const connect = (...args) => {
    const info = args.find(arg => arg !== null && typeof arg === "object") ?? {};
    const key = ++nextPort;
    const port = makePort(key, info.name ?? "");
    send({ kind: "connect", port: key, name: port.name, url: location.href });
    return port;
  };
  const inbound = {
    port: (key, kind, message) => (kind === "message" ? ports.get(key)?.deliver(message) : ports.get(key)?.end()),
    tabConnect: (messageId, key, name, sender) => {
      const isHandled = onConnect.set.size > 0;
      if (isHandled) {
        const port = makePort(key, name, sender);
        onConnect.set.forEach(listener => listener(port));
      }
      send({ kind: "tabAnswer", messageId, isHandled, isResponded: isHandled });
    },
    tabMessage: async (messageId, message, sender) => {
      const outcome = await dispatch(onMessage.set, message, sender);
      send({ kind: "tabAnswer", messageId, ...outcome });
    }
  };
  globalThis.__devRelayEmit = (path, args) => {
    const internal = path.startsWith("__") && inbound[path.slice(2)];
    if (internal) return void internal(...args);
    for (const listener of listeners.get(path) ?? []) listener(...args);
  };
  // Before a newer copy of the scripts starts here, the older one's listeners go
  globalThis.__devRelayReset = () => {
    listeners.clear();
    onMessage.set.clear();
    onConnect.set.clear();
  };
  const call = (path, args) => request({ kind: "call", path, args });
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
    "runtime.lastError": () => lastError,
    "runtime.sendMessage": () => sendMessage,
    "runtime.connect": () => connect,
    "runtime.onMessage": () => onMessage,
    "runtime.onConnect": () => onConnect,
    "i18n.getMessage": () => i18n.getMessage,
    "i18n.getUILanguage": () => () => i18n.uiLanguage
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
    // A namespace is made anew on each read, so what a script puts in one is kept here: the
    // rebuilt messages replace `i18n.getMessage`
    set(_, key, value) {
      fixed[path ? `${path}.${key}` : key] = () => value;
      return true;
    },
    apply(_, __, args) {
      const callback = typeof args.at(-1) === "function" ? args.pop() : null;
      return withCallback(call(path, args), callback);
    }
  });
  globalThis.chrome = namespace("");
  globalThis.browser = globalThis.chrome;
})"#;
