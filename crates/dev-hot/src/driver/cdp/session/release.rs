//! What the old background holds open beyond its extension listeners, released before the new
//! script runs, as a stopping worker would release it.

use crate::driver::cdp::protocol::EvaluateParams;
use crate::driver::cdp::session::Session;
use crate::driver::cdp::worker_hooks::WORKER_HOOKS;
use crate::error::Result;

/// Disconnects every recorded port, so the other end (a page, an offscreen document, another
/// extension or a native host) hears of it and connects to the new copy.
const DISCONNECT_PORTS: &str = r"(() => {
  for (const port of globalThis.__devPorts ?? []) {
    try {
      port.disconnect();
    } catch {}
  }
  globalThis.__devPorts?.clear();
})()";
/// Detaches every debugger the extension attached, so the new script can attach again. The browser
/// refuses to detach another client's, which stays.
const DETACH_DEBUGGERS: &str = r"(async () => {
  const api = globalThis.chrome?.debugger;
  const targets = await api?.getTargets() ?? [];
  await Promise.allSettled(targets
    .filter(target => target.attached)
    .map(({ tabId, id }) => api.detach(tabId === undefined ? { targetId: id } : { tabId })));
})()";
/// The interfaces whose instances stay connected until closed.
const CONNECTION_INTERFACES: [&str; 4] = [
    "WebSocket",
    "WebTransport",
    "BroadcastChannel",
    "IDBDatabase",
];
/// Called on the live instances of one interface; keeps them for [`RELEASE_FUNCTION`].
const COLLECT_CONNECTIONS: &str = r"function () {
  (globalThis.__devConnections ??= []).push(...this);
}";
/// Called on the array of the worker's live functions: removes the listeners of the global scope
/// and of the collected connections, then closes those. The debugger lists no listeners in a
/// worker, and removing one that was never added does nothing, so every function is tried. A
/// socket reports its close later, which an old listener would answer by connecting again.
const RELEASE_FUNCTION: &str = r#"function () {
  const globalTypes = [
    "activate", "backgroundfetchabort", "backgroundfetchclick", "backgroundfetchfail",
    "backgroundfetchsuccess", "canmakepayment", "cookiechange", "error", "fetch", "install",
    "languagechange", "message", "messageerror", "notificationclick", "notificationclose",
    "offline", "online", "paymentrequest", "periodicsync", "push", "pushsubscriptionchange",
    "rejectionhandled", "securitypolicyviolation", "sync", "unhandledrejection",
  ];
  // A closed connection hears nothing else, and each type costs a pass over every function
  const connectionTypes = ["close", "error"];
  const listeners = this.filter(listener => typeof listener === "function" && !listener.isDevServerOwn);
  const silence = (target, types) => {
    for (const type of types) {
      if (`on${type}` in target) {
        target[`on${type}`] = null;
      }
      for (const listener of listeners) {
        for (const capture of [false, true]) {
          try {
            target.removeEventListener(type, listener, { capture });
          } catch {}
        }
      }
    }
  };
  silence(globalThis, globalTypes);
  for (const connection of globalThis.__devConnections ?? []) {
    try {
      // A transport takes no listeners
      if (connection.removeEventListener) {
        silence(connection, connectionTypes);
      }
      connection.close();
    } catch {}
  }
  delete globalThis.__devConnections;
}"#;

impl Session {
    /// Releases what the worker's old script holds open, and hooks a worker the dev server joined
    /// late, so the new script's own are known next time.
    pub(super) async fn release_background(&mut self) -> Result<()> {
        for interface in CONNECTION_INTERFACES {
            // An interface the browser lacks stands as an object nothing inherits from
            let prototype = format!("globalThis.{interface}?.prototype ?? {{}}");
            self.call_on_instances(&prototype, COLLECT_CONNECTIONS, None)
                .await?;
        }
        self.call_on_functions(RELEASE_FUNCTION, None).await?;
        self.evaluated(&EvaluateParams::awaited(DETACH_DEBUGGERS))
            .await?;
        // Ports go last, so a peer that connects again at once waits the least for the new script
        for expression in [DISCONNECT_PORTS, WORKER_HOOKS] {
            self.evaluated(&EvaluateParams::by_value(expression))
                .await?;
        }
        Ok(())
    }
}
