//! The runtime state Firefox drops with the add-on it replaces. `storage.session` is handed over
//! in the parent process before the new build's first script; the rest goes through the
//! extension's own APIs (`continuity::state`), in the background it replaces and then in the new
//! one.

use serde_json::Value;
use tokio::time::sleep;

use crate::continuity::state::{RuntimeState, SAVE_EXPRESSION, SETTLE_TIME};
use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::RdpClient;
use crate::error::Result;

/// Hands the running add-on's `storage.session` to the add-on that starts after it, before any of
/// its scripts.
const SESSION_EXPRESSION: &str = r#"(() => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension) return false;
  const { Management } = ChromeUtils.importESModule("resource://gre/modules/Extension.sys.mjs");
  const { extensionStorageSession } = ChromeUtils.importESModule("resource://gre/modules/ExtensionStorage.sys.mjs");
  const shared = Cu.getGlobalForObject(Services);
  const KEY = Symbol.for("ext-dev-server.session");
  if (shared[KEY]) Management.off("startup", shared[KEY]);
  const items = extensionStorageSession.get(extension, null);
  shared[KEY] = (_, started) => {
    if (started.id !== extension.id || started === extension) return;
    Management.off("startup", shared[KEY]);
    delete shared[KEY];
    extensionStorageSession.set(started, items);
  };
  Management.on("startup", shared[KEY]);
  return true;
})()"#;

impl RdpClient {
    /// Before an install: hands `storage.session` over, and reads the rest from the running
    /// background, waking it if it sleeps. `None` when there is nothing to put back.
    pub(in crate::driver::rdp) async fn save_state(
        &self,
        connection: &Connection,
    ) -> Result<Option<RuntimeState>> {
        let is_installed = value_in_parent(connection, SESSION_EXPRESSION).await?;
        let has_running_addon = is_installed == Value::Bool(true);
        if !has_running_addon {
            return Ok(None);
        }
        let Some(saved) = self.evaluate_woken(SAVE_EXPRESSION).await? else {
            return Ok(None);
        };
        let saved: RuntimeState = serde_json::from_value(saved)?;
        Ok(Some(saved).filter(|saved| !saved.is_empty()))
    }

    /// Puts the `saved` state back into the new background, once it is up.
    pub(in crate::driver::rdp) async fn restore_state(&self, saved: &RuntimeState) -> Result<()> {
        self.evaluate_woken("true").await?;
        sleep(SETTLE_TIME).await;
        let expression = saved.restore_expression()?;
        let refused = self.evaluate_woken(&expression).await?.unwrap_or_default();
        for item in refused.as_array().into_iter().flatten() {
            tracing::warn!("not carried over the reload: {item}");
        }
        Ok(())
    }
}
