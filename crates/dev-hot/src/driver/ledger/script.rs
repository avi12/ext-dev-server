//! The ledger's own code, run in a page's or an isolated world.

/// Installs the ledger in a world unless it has one; true when it was installed now. Its config
/// replaces `__CONFIG__`.
pub(super) const INSTALL: &str = r#"(() => {
  const { key, origin, isIsolated, globals, self, build, unnamed, protocols } = __CONFIG__;
  if (protocols && !protocols.includes(location.protocol)) return false;
  const UNNAMED = unnamed?.frame;
  const KEY = Symbol.for(key);
  if (globalThis[KEY]) return false;
  const { apply, construct } = Reflect;
  const COPY_URL = new RegExp(`(?:chrome|moz)-extension://[^/\\s]+/[^\\s:?#)]+|[\\w./-]+\\?${build}=[\\w&=]+`);
  const ORIGIN = /^(?:chrome|moz)-extension:\/\/[^/]+\//;
  const safely = step => {
    try {
      step();
    } catch {}
  };
  let current = null;
  const copyOf = () => {
    const limit = Error.stackTraceLimit;
    Error.stackTraceLimit = 8;
    const stack = String(new Error().stack ?? "");
    Error.stackTraceLimit = limit;
    for (const line of stack.split("\n")) {
      const frame = line.trim();
      if (!frame || frame === "Error" || frame.includes(self)) continue;
      if (UNNAMED && frame.includes(UNNAMED)) return UNNAMED;
      const url = COPY_URL.exec(frame)?.[0];
      const isOurs = url !== undefined && (url.includes(build) || origin === null || url.startsWith(origin));
      if (isOurs) return url;
      break;
    }
    return isIsolated ? current : null;
  };
  const copies = new Map();
  const entryOf = url => {
    let entry = copies.get(url);
    if (!entry) {
      const file = url === UNNAMED ? unnamed.file ?? UNNAMED : url.replace(ORIGIN, "").replace(/\?.*$/, "");
      entry = { file, steps: new Set(), listeners: new Set(), nodes: [] };
      copies.set(url, entry);
    }
    return entry;
  };
  const record = (url, step) => entryOf(url).steps.add(step);
  // A released copy's code may still run (a promise it awaited, a callback the page holds): what
  // it would start then is refused, so nothing it took down comes back
  const releasedCopies = new Set();
  const isReleased = url => url !== null && releasedCopies.has(url);
  const replays = [];
  const fire = (registration, type) => {
    const { target, listener } = registration;
    const event = new CustomEvent(type, { bubbles: true });
    for (const field of ["target", "currentTarget", "srcElement"]) Object.defineProperty(event, field, { value: target });
    safely(() => typeof listener === "function" ? apply(listener, target, [event]) : listener.handleEvent(event));
  };

  const listeners = EventTarget.prototype;
  const add = listeners.addEventListener;
  const remove = listeners.removeEventListener;
  const captureOf = options => typeof options === "boolean" ? options : Boolean(options?.capture);
  const registered = new WeakMap();
  listeners.addEventListener = function addEventListener(type, listener, options) {
    const url = listener ? copyOf() : null;
    if (isReleased(url)) return undefined;
    const outcome = apply(add, this, [type, listener, options]);
    if (!url) return outcome;
    const entry = entryOf(url);
    const target = this;
    const capture = captureOf(options);
    const registration = { target, type, listener, capture, entry };
    registration.step = () => apply(remove, target, [type, listener, capture]);
    entry.steps.add(registration.step);
    entry.listeners.add(registration);
    if (!registered.has(listener)) registered.set(listener, new Set());
    registered.get(listener).add(registration);
    const now = Date.now();
    for (const replay of replays) {
      if (replay.url === url && replay.until >= now && replay.target === target && replay.type === type) {
        queueMicrotask(() => fire(registration, type));
      }
    }
    return outcome;
  };
  listeners.removeEventListener = function removeEventListener(type, listener, options) {
    const capture = captureOf(options);
    const registrations = (listener && registered.get(listener)) || [];
    for (const registration of registrations) {
      if (registration.target !== this || registration.type !== type || registration.capture !== capture) continue;
      registration.entry.steps.delete(registration.step);
      registration.entry.listeners.delete(registration);
      registrations.delete(registration);
    }
    return apply(remove, this, [type, listener, options]);
  };

  for (const name of ["MutationObserver", "ResizeObserver", "IntersectionObserver", "PerformanceObserver"]) {
    const prototype = globalThis[name]?.prototype;
    const observe = prototype?.observe;
    if (typeof observe !== "function") continue;
    const seen = new WeakSet();
    prototype.observe = function (...args) {
      if (isReleased(copyOf())) return undefined;
      if (!seen.has(this)) {
        seen.add(this);
        const url = copyOf();
        const observer = this;
        if (url) record(url, () => observer.disconnect());
      }
      return apply(observe, this, args);
    };
  }

  const timer = (start, clear, isOnce) => {
    const original = globalThis[start];
    const cancel = globalThis[clear];
    if (typeof original !== "function") return;
    globalThis[start] = function (callback, ...rest) {
      const url = copyOf();
      if (!url) return apply(original, globalThis, [callback, ...rest]);
      if (isReleased(url)) return 0;
      const entry = entryOf(url);
      let step;
      const run = isOnce && typeof callback === "function"
        ? function (...args) {
          entry.steps.delete(step);
          return apply(callback, this, args);
        }
        : callback;
      const id = apply(original, globalThis, [run, ...rest]);
      step = () => apply(cancel, globalThis, [id]);
      entry.steps.add(step);
      return id;
    };
  };
  timer("setTimeout", "clearTimeout", true);
  timer("setInterval", "clearInterval", false);
  timer("requestAnimationFrame", "cancelAnimationFrame", true);
  timer("requestIdleCallback", "cancelIdleCallback", true);

  // The nodes a copy adds to the document, removed when it is released, after what could put them
  // back has stopped. Held weakly, so a copy that inserts often keeps no detached node alive
  const NODE_PRUNE_AT = 512;
  const insertedBy = node => node instanceof DocumentFragment ? [...node.childNodes] : node instanceof Node ? [node] : [];
  const refused = { appendChild: args => args[0], insertBefore: args => args[0], replaceChild: args => args[1], insertAdjacentElement: () => null };
  const insertedNodes = new WeakSet();
  // A ledger that joins a document with a body is late: the browser's own copy may have put nodes
  // there that nothing recorded. The one that can be told is the twin of a node a rebuilt copy
  // creates: same parent, tag and id. Without an id it may as well be the page's, so it stays
  const isLate = !isIsolated && Boolean(globalThis.document?.body);
  const createdNodes = new WeakSet();
  if (isLate) {
    for (const name of ["createElement", "createElementNS"]) {
      const create = Document.prototype[name];
      Document.prototype[name] = function (...args) {
        const element = apply(create, this, args);
        if (copyOf()?.includes(build)) createdNodes.add(element);
        return element;
      };
    }
  }
  const removeTwins = node => {
    if (!createdNodes.has(node) || !node.id || !node.isConnected) return;
    for (const other of [...(node.parentNode?.children ?? [])]) {
      const isTwin = other !== node && !insertedNodes.has(other) && other.id === node.id && other.localName === node.localName;
      if (isTwin) safely(() => other.remove());
    }
  };
  const insertion = (prototype, name, nodesOf) => {
    const original = prototype?.[name];
    if (typeof original !== "function") return;
    prototype[name] = function (...args) {
      const url = copyOf();
      if (!url) return apply(original, this, args);
      if (isReleased(url)) return refused[name]?.(args);
      // A node already in the document is the page's, only moved - releasing the copy leaves it be
      const nodes = nodesOf(args).flatMap(insertedBy).filter(node => !node.isConnected);
      const outcome = apply(original, this, args);
      const entry = entryOf(url);
      for (const node of nodes) {
        entry.nodes.push(new WeakRef(node));
        insertedNodes.add(node);
        removeTwins(node);
      }
      if (entry.nodes.length > NODE_PRUNE_AT) entry.nodes = entry.nodes.filter(node => node.deref()?.isConnected);
      return outcome;
    };
  };
  for (const name of ["appendChild", "insertBefore", "replaceChild"]) insertion(globalThis.Node?.prototype, name, args => [args[0]]);
  for (const owner of [globalThis.Element, globalThis.Document, globalThis.DocumentFragment]) {
    for (const name of ["append", "prepend"]) insertion(owner?.prototype, name, args => args);
  }
  for (const owner of [globalThis.Element, globalThis.CharacterData, globalThis.DocumentType]) {
    for (const name of ["before", "after", "replaceWith"]) insertion(owner?.prototype, name, args => args);
  }
  insertion(globalThis.Element?.prototype, "insertAdjacentElement", args => [args[1]]);

  for (const name of ["BroadcastChannel", "WebSocket", "EventSource"]) {
    const Original = globalThis[name];
    if (typeof Original !== "function") continue;
    globalThis[name] = new Proxy(Original, {
      construct(target, args, newTarget) {
        const instance = construct(target, args, newTarget);
        const url = copyOf();
        if (url) record(url, () => instance.close());
        return instance;
      }
    });
  }

  for (const path of globals) {
    const keys = path.split(".");
    const key = keys.pop();
    let owner = globalThis;
    for (const part of keys) owner = owner?.[part];
    if (owner === null || (typeof owner !== "object" && typeof owner !== "function")) continue;
    const own = Object.getOwnPropertyDescriptor(owner, key);
    if (own && (!own.configurable || !("value" in own))) continue;
    let value = owner[key];
    Object.defineProperty(owner, key, {
      configurable: true,
      enumerable: own?.enumerable ?? false,
      get() {
        return value;
      },
      set(next) {
        if (this !== owner) {
          Object.defineProperty(this, key, { value: next, writable: true, configurable: true, enumerable: true });
          return;
        }
        const url = copyOf();
        if (url) {
          const previous = value;
          record(url, () => {
            if (value === next) value = previous;
          });
        }
        value = next;
      }
    });
  }

  const read = getter => {
    try {
      return getter();
    } catch {
      return undefined;
    }
  };
  const api = isIsolated ? globalThis.chrome : undefined;
  const connect = read(() => api.runtime.connect);
  if (typeof connect === "function") {
    api.runtime.connect = function (...args) {
      const port = apply(connect, this, args);
      const url = copyOf();
      if (url) record(url, () => port.disconnect());
      return port;
    };
  }
  const namespaces = read(() => Object.values(api ?? {}).concat(Object.values(api?.storage ?? {}))) ?? [];
  for (const namespace of namespaces) {
    for (const [name, event] of read(() => Object.entries(namespace ?? {})) ?? []) {
      const addListener = read(() => event?.addListener);
      if (!name.startsWith("on") || typeof addListener !== "function") continue;
      event.addListener = function (listener, ...rest) {
        const url = copyOf();
        const target = this;
        if (url) record(url, () => target.removeListener(listener));
        return apply(addListener, this, [listener, ...rest]);
      };
    }
  }

  Object.defineProperty(globalThis, KEY, {
    value: Object.freeze({
      begin(url) {
        releasedCopies.delete(url);
        current = url;
      },
      copies() {
        return [...copies].map(([url, entry]) => ({ url, file: entry.file, held: entry.steps.size }));
      },
      has(file) {
        for (const entry of copies.values()) {
          if (entry.file === file || entry.file === UNNAMED) return true;
        }
        return false;
      },
      release(file, keep) {
        let released = 0;
        for (const [url, entry] of [...copies]) {
          if (url === keep || (file !== null && entry.file !== file && entry.file !== UNNAMED)) continue;
          for (const step of [...entry.steps].reverse()) {
            safely(step);
            released++;
          }
          for (const node of entry.nodes) {
            const inserted = node.deref();
            if (inserted?.isConnected) {
              safely(() => inserted.remove());
              released++;
            }
          }
          copies.delete(url);
          releasedCopies.add(url);
        }
        return released;
      },
      replay(url, targetName, type, span) {
        const target = targetName === "document" ? document : globalThis;
        const now = Date.now();
        replays.splice(0, replays.length, ...replays.filter(replay => replay.until >= now));
        replays.push({ url, target, type, until: now + span });
        let fired = 0;
        for (const registration of copies.get(url)?.listeners ?? []) {
          if (registration.target !== target || registration.type !== type) continue;
          fire(registration, type);
          fired++;
        }
        return fired;
      }
    })
  });
  return true;
})()"#;
