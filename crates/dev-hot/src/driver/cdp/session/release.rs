//! What the old background holds open beyond its listeners, released before the new script runs.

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

impl Session {
    /// Releases what the worker's old script holds open, and hooks a worker the dev server joined
    /// late, so the new script's own are known next time.
    pub(super) async fn release_background(&mut self) -> Result<()> {
        for expression in [DISCONNECT_PORTS, WORKER_HOOKS] {
            self.evaluated(&EvaluateParams::by_value(expression))
                .await?;
        }
        Ok(())
    }
}
