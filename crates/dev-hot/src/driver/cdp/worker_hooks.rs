//! What the dev server records in the background from each script's first statement on, for what
//! can't be found there later: a later script's calls go through the same hooks.

/// The busy probe's statements for what a swap or a reload would cut off in any extension: a
/// sign-in window waiting for its answer, and a tab being captured.
pub(super) const BUILT_IN_JOB_CHECK: &str = r#"if (globalThis.__devAuthFlows > 0) return true;
const captures = await globalThis.chrome?.tabCapture?.getCapturedTabs?.() ?? [];
if (captures.some(({ status }) => status === "pending" || status === "active")) return true;"#;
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
  // No API tells whether a sign-in window waits, so the calls are counted until they settle
  const identity = api?.identity;
  const launch = identity?.launchWebAuthFlow;
  if (launch) {
    globalThis.__devAuthFlows = 0;
    const settle = () => {
      globalThis.__devAuthFlows--;
    };
    settle.isDevServerOwn = true;
    identity.launchWebAuthFlow = (details, callback) => {
      globalThis.__devAuthFlows++;
      try {
        if (typeof callback === "function") {
          return launch.call(identity, details, (...results) => {
            settle();
            callback(...results);
          });
        }
        const flow = launch.call(identity, details);
        flow.then(settle, settle);
        return flow;
      } catch (error) {
        settle();
        throw error;
      }
    };
  }
  // A reload closes the offscreen document, and no API tells what it was made with
  const offscreen = api?.offscreen;
  const create = offscreen?.createDocument;
  if (create) {
    offscreen.createDocument = (details, ...rest) => {
      const remember = () => {
        globalThis.__devOffscreen = details;
      };
      remember.isDevServerOwn = true;
      const outcome = create.call(offscreen, details, ...rest);
      if (outcome?.then) {
        outcome.then(remember, () => {});
      } else {
        remember();
      }
      return outcome;
    };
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
