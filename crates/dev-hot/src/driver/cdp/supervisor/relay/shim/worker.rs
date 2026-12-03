//! The background's side of the relay: the calls the dev server makes into it, and the messages and
//! ports between it and the relayed worlds.

/// Defines the calls the dev server makes into the background, called with the event a change of
/// the registered content scripts is reported as. It returns `true` once defined.
pub(super) const WORKER_HELPERS: &str = r#"(registrationEvent => {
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

/// Called with [`DISPATCH`](super::dispatch::DISPATCH): keeps the background's `runtime.onMessage`
/// and `runtime.onConnect` listeners from its first statement on, so a relayed world's messages and
/// ports reach them as a content script's would (`__devRelayInbound`), and hands the relayed tabs
/// (`__devRelayTabs`) what `tabs.sendMessage` sends them over the dev server.
pub(super) const WORKER_MESSAGING: &str = r#"(dispatch => {
  if (globalThis.__devRelayInbound) return;
  const api = globalThis.chrome;
  const registry = globalThis.__devRelayRegistry = { message: new Set(), connect: new Set() };
  for (const [kind, event] of [["message", api?.runtime?.onMessage], ["connect", api?.runtime?.onConnect]]) {
    if (!event) continue;
    const add = event.addListener;
    const remove = event.removeListener;
    event.addListener = function (listener, ...rest) {
      registry[kind].add(listener);
      return add.call(this, listener, ...rest);
    };
    event.removeListener = function (listener, ...rest) {
      registry[kind].delete(listener);
      return remove.call(this, listener, ...rest);
    };
  }
  const receivingEnd = () => new Error("Could not establish connection. Receiving end does not exist.");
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
  const senderOf = async ({ tab, isTop, url }) => {
    const sender = { id: api.runtime.id, url, origin: new URL(url).origin };
    const details = tab == null ? undefined : await api.tabs?.get(tab).catch(() => undefined);
    if (details) Object.assign(sender, { tab: details, frameId: isTop ? 0 : undefined });
    return sender;
  };
  const ports = new Map();
  // A port's requests reach the background in any order, so they run by their numbers, the
  // connect first
  const lanes = new Map();
  const inOrder = (key, sequence, step) => {
    const lane = lanes.get(key) ?? { next: 0, held: new Map(), chain: Promise.resolve() };
    lanes.set(key, lane);
    lane.held.set(sequence, step);
    while (lane.held.has(lane.next)) {
      const ready = lane.held.get(lane.next);
      lane.held.delete(lane.next);
      lane.next++;
      lane.chain = lane.chain.then(ready, ready);
    }
    return null;
  };
  const keyOf = request => `${request.relay}#${request.port}`;
  const toRelay = (relay, args) => __devRelayEvent(JSON.stringify({ path: "__port", relay, args }));
  const pending = new Map();
  let nextMessage = 0;
  const settle = id => {
    const entry = pending.get(id);
    if (!entry || entry.count === null || entry.answered < entry.count) return;
    pending.delete(id);
    // No relayed world of the tab is left: its document has the extension's own scripts again
    if (entry.count === 0) entry.fallback().then(entry.resolve, entry.reject);
    else if (entry.isHandled) entry.resolve(undefined);
    else entry.reject(receivingEnd());
  };
  const openPort = async request => {
    const key = keyOf(request);
    const port = { name: request.name, sender: await senderOf(request), onMessage: localEvent(), onDisconnect: localEvent() };
    let isOpen = true;
    const close = () => {
      if (!isOpen) return false;
      isOpen = false;
      ports.delete(key);
      return true;
    };
    port.postMessage = message => {
      if (!isOpen) throw new Error("Attempting to use a disconnected port object");
      toRelay(request.relay, [request.port, "message", message]);
    };
    port.disconnect = () => {
      if (close()) toRelay(request.relay, [request.port, "disconnect"]);
    };
    ports.set(key, {
      deliver: message => port.onMessage.set.forEach(listener => listener(message, port)),
      end: () => close() && port.onDisconnect.set.forEach(listener => listener(port))
    });
    if (registry.connect.size === 0) port.disconnect();
    registry.connect.forEach(listener => listener(port));
  };
  const handlers = {
    async message(request) {
      if (registry.message.size === 0) throw receivingEnd();
      const outcome = await dispatch(registry.message, request.message, await senderOf(request));
      if (outcome.error != null) throw new Error(outcome.error);
      return outcome.value ?? null;
    },
    connect: request => inOrder(keyOf(request), 0, () => openPort(request)),
    portMessage: request => inOrder(keyOf(request), request.seq, () => ports.get(keyOf(request))?.deliver(request.message)),
    portDisconnect: request => inOrder(keyOf(request), request.seq, () => {
      lanes.delete(keyOf(request));
      ports.get(keyOf(request))?.end();
    }),
    tabAnswer({ messageId, isHandled, isResponded, value, error }) {
      const entry = pending.get(messageId);
      if (!entry) return null;
      if (isResponded) {
        pending.delete(messageId);
        if (error == null) entry.resolve(value ?? undefined);
        else entry.reject(new Error(error));
        return null;
      }
      entry.answered++;
      entry.isHandled ||= isHandled;
      settle(messageId);
      return null;
    },
    tabCount({ messageId, count }) {
      const entry = pending.get(messageId);
      if (entry) {
        entry.count = count;
        settle(messageId);
      }
      return null;
    }
  };
  globalThis.__devRelayInbound = async request => (await handlers[request.kind]?.(request)) ?? null;
  const tabs = api?.tabs;
  const original = tabs?.sendMessage;
  if (typeof original !== "function") return;
  tabs.sendMessage = function (tabId, message, ...rest) {
    if (!globalThis.__devRelayTabs?.has(tabId)) return original.call(this, tabId, message, ...rest);
    const callback = typeof rest.at(-1) === "function" ? rest.pop() : null;
    const options = rest[0] ?? {};
    const messageId = ++nextMessage;
    const promise = new Promise((resolve, reject) => {
      const fallback = () => original.call(tabs, tabId, message, options);
      pending.set(messageId, { resolve, reject, fallback, count: null, answered: 0, isHandled: false });
    });
    const sender = { id: api.runtime.id, url: location.href, origin: location.origin };
    const args = [messageId, message, sender];
    __devRelayEvent(JSON.stringify({ path: "__tabMessage", tab: tabId, frameId: options.frameId ?? null, args }));
    if (!callback) return promise;
    promise.then(callback, () => callback());
  };
})"#;
