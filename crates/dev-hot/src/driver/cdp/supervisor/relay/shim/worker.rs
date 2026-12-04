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

/// Called with [`DISPATCH`](super::dispatch::DISPATCH): keeps the context's `runtime.onMessage`
/// and `runtime.onConnect` listeners from its first statement on, so a relayed world's messages and
/// ports reach them as a content script's would (`__devRelayInbound`), and hands the relayed tabs
/// (`__devRelayTabs`) what `tabs.sendMessage` sends them over the dev server. The background runs
/// it, and so does each of the extension's pages a relayed world's message is handed to.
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
  const senderOf = async ({ tab, isTop, frame, url }) => {
    const sender = { id: api.runtime.id, url, origin: new URL(url).origin };
    const details = tab == null ? undefined : await api.tabs?.get(tab).catch(() => undefined);
    if (details) Object.assign(sender, { tab: details, frameId: frame ?? (isTop ? 0 : undefined) });
    return sender;
  };
  const ports = new Map();
  // A port's requests reach the background in any order, so they run by their numbers, the
  // connect first
  const lanes = new Map();
  // A port the background opened with tabs.connect is named by a string, and has no connect to
  // wait for; one a relayed world opened is numbered by it
  const isOpenedHere = port => typeof port === "string";
  const inOrder = (request, step) => {
    const key = `${request.relay}#${request.port}`;
    const first = isOpenedHere(request.port) ? 1 : 0;
    const sequence = request.seq ?? 0;
    const lane = lanes.get(key) ?? { next: first, held: new Map(), chain: Promise.resolve() };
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
  const keyOf = request => (isOpenedHere(request.port) ? request.port : `${request.relay}#${request.port}`);
  const toRelay = (relay, args) => __devRelayEvent(JSON.stringify({ path: "__port", relay, args }));
  const toTab = (tab, frameId, args) => __devRelayEvent(JSON.stringify({ path: "__port", tab, frameId, args }));
  // A port of the background's, whose other end is in relayed worlds; `route` carries what it sends
  const makePort = (key, name, sender, route) => {
    const port = { name, sender, onMessage: localEvent(), onDisconnect: localEvent() };
    let isOpen = true;
    const close = () => {
      if (!isOpen) return false;
      isOpen = false;
      ports.delete(key);
      return true;
    };
    port.postMessage = message => {
      if (!isOpen) throw new Error("Attempting to use a disconnected port object");
      route.post(message);
    };
    port.disconnect = () => {
      if (close()) route.disconnect();
    };
    const entry = {
      deliver: message => port.onMessage.set.forEach(listener => listener(message, port)),
      end: () => close() && port.onDisconnect.set.forEach(listener => listener(port))
    };
    ports.set(key, entry);
    return { port, entry };
  };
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
    const route = {
      post: message => toRelay(request.relay, [request.port, "message", message]),
      disconnect: () => toRelay(request.relay, [request.port, "disconnect"])
    };
    const { port } = makePort(keyOf(request), request.name, await senderOf(request), route);
    if (registry.connect.size === 0) port.disconnect();
    registry.connect.forEach(listener => listener(port));
  };
  const handlers = {
    sender: request => senderOf(request),
    deliver: ({ message, sender }) => dispatch(registry.message, message, sender),
    connect: request => inOrder(request, () => openPort(request)),
    portMessage: request => inOrder(request, () => ports.get(keyOf(request))?.deliver(request.message)),
    portDisconnect: request => inOrder(request, () => ports.get(keyOf(request))?.end()),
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
  globalThis.__devRelaySenderOf = senderOf;
  globalThis.__devRelayInbound = async request => (await handlers[request.kind]?.(request)) ?? null;
  const tabs = api?.tabs;
  const ownSender = () => ({ id: api.runtime.id, url: location.href, origin: location.origin });
  const connect = tabs?.connect;
  let nextPort = 0;
  if (typeof connect === "function") {
    tabs.connect = function (tabId, info = {}) {
      if (!globalThis.__devRelayTabs?.has(tabId)) return connect.call(this, tabId, info);
      const key = `tab-port-${++nextPort}`;
      const frameId = info.frameId ?? null;
      let native = null;
      // What the port sends before a relayed world has taken it waits, so it never arrives first
      let held = [];
      const send = args => (held ? held.push(args) : toTab(tabId, frameId, args));
      const route = {
        post: message => (native ? native.postMessage(message) : send([key, "message", message])),
        disconnect: () => (native ? native.disconnect() : send([key, "disconnect"]))
      };
      const release = () => {
        const waiting = held ?? [];
        held = null;
        waiting.forEach(args => (native ? (args[1] === "message" ? native.postMessage(args[2]) : native.disconnect()) : toTab(tabId, frameId, args)));
      };
      const { port, entry } = makePort(key, info.name ?? "", undefined, route);
      const messageId = ++nextMessage;
      // No relayed world of the tab is left: the browser's own port carries it instead
      const fallback = async () => {
        native = connect.call(tabs, tabId, info);
        native.onMessage.addListener(message => entry.deliver(message));
        native.onDisconnect.addListener(() => entry.end());
        release();
      };
      const reject = () => {
        held = null;
        entry.end();
      };
      pending.set(messageId, { resolve: release, reject, fallback, count: null, answered: 0, isHandled: false });
      const args = [messageId, key, port.name, ownSender()];
      __devRelayEvent(JSON.stringify({ path: "__tabConnect", tab: tabId, frameId, args }));
      return port;
    };
  }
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
    const args = [messageId, message, ownSender()];
    __devRelayEvent(JSON.stringify({ path: "__tabMessage", tab: tabId, frameId: options.frameId ?? null, args }));
    if (!callback) return promise;
    promise.then(callback, () => callback());
  };
})"#;
