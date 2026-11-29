//! What the dev server records in the background from each script's first statement on, for what
//! can't be found there later: a later script's calls go through the same hooks.

/// Defines the hooks once per worker. Ports are the browser's own objects, which a heap query
/// skips, so each one is recorded as it is opened or accepted.
pub(in crate::driver::cdp) const WORKER_HOOKS: &str = r#"(() => {
  if (globalThis.__devPorts) return;
  const ports = globalThis.__devPorts = new Set();
  const track = port => {
    const isNew = !ports.has(port);
    if (isNew) {
      const forget = () => ports.delete(port);
      forget.isDevServerOwn = true;
      ports.add(port);
      port.onDisconnect.addListener(forget);
    }
    return port;
  };
  const api = globalThis.chrome;
  for (const [owner, name] of [[api?.runtime, "connect"], [api?.runtime, "connectNative"], [api?.tabs, "connect"]]) {
    const original = owner?.[name];
    if (typeof original !== "function") continue;
    owner[name] = (...args) => track(original.apply(owner, args));
  }
  // The icon last set for every tab is the extension's state, which a redraw must keep
  const action = api?.action;
  const setIcon = action?.setIcon;
  if (setIcon) {
    action.setIcon = (...args) => {
      const [details] = args;
      if (details?.tabId === undefined) {
        globalThis.__devIcon = details;
      }
      return setIcon.apply(action, args);
    };
    action.setIcon.ofBrowser = setIcon;
  }
  // Registered beside the extension's own listeners and removed with them on a swap, so a port is
  // never accepted while only the dev server listens
  const accept = port => {
    track(port);
  };
  for (const name of ["onConnect", "onConnectExternal", "onUserScriptConnect"]) {
    const event = api?.runtime?.[name];
    if (!event) continue;
    const add = event.addListener;
    event.addListener = (...args) => {
      add.call(event, accept);
      add.apply(event, args);
    };
  }
})();"#;
