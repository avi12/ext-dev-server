//! The runtime state Firefox drops with the add-on it replaces: `storage.session`, alarms,
//! registered content and user scripts, and `declarativeNetRequest`'s session rules and enabled
//! rulesets. `storage.session` and the alarms are handed over in the parent process as the new
//! add-on starts, so no script of it finds them missing; the rest goes through the extension's own
//! APIs, in the background it replaces and then in the new one.

use serde_json::Value;
use tokio::time::sleep;

use crate::continuity::state::{RuntimeState, SAVE_EXPRESSION, SETTLE_TIME};
use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::RdpClient;
use crate::error::Result;

/// Hands the running add-on's `storage.session` and alarms to the add-on that starts after it,
/// before any of its scripts. An alarm due before the new background can listen fires a little
/// later instead of unheard.
const HAND_OVER_EXPRESSION: &str = r#"(() => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension) return false;
  const { Management } = ChromeUtils.importESModule("resource://gre/modules/Extension.sys.mjs");
  const { extensionStorageSession } = ChromeUtils.importESModule("resource://gre/modules/ExtensionStorage.sys.mjs");
  const shared = Cu.getGlobalForObject(Services);
  const { ExtensionParent } = ChromeUtils.importESModule("resource://gre/modules/ExtensionParent.sys.mjs");
  const alarmsOf = owner => owner.hasPermission("alarms")
    ? ExtensionParent.apiManager.getAPI("alarms", owner, "addon_parent")
    : null;
  const DUE_DELAY_MS = 5000;
  const KEY = Symbol.for("ext-dev-server.session");
  if (shared[KEY]) Management.off("startup", shared[KEY]);
  const items = extension.hasPermission("storage")
    ? extensionStorageSession.get(extension, null)
    : null;
  const alarms = [...alarmsOf(extension)?.alarms.values() ?? []];
  shared[KEY] = (_, started) => {
    if (started.id !== extension.id || started === extension) return;
    Management.off("startup", shared[KEY]);
    delete shared[KEY];
    if (items) extensionStorageSession.set(started, items);
    const api = alarms.length ? alarmsOf(started) : null;
    if (!api) return;
    // As `alarms.create` makes them, which takes a context there is none of here
    for (const { constructor: Alarm, name, scheduledTime, periodInMinutes } of alarms) {
      const when = Math.max(scheduledTime, Date.now() + DUE_DELAY_MS);
      api.alarms.set(name, new Alarm(api, name, { when, periodInMinutes }));
    }
  };
  Management.on("startup", shared[KEY]);
  return true;
})()"#;

impl RdpClient {
    /// Before an install: hands `storage.session` and the alarms over, and reads the rest from the running
    /// background, waking it if it sleeps. `None` when there is nothing to put back.
    pub(in crate::driver::rdp) async fn save_state(
        &self,
        connection: &Connection,
    ) -> Result<Option<RuntimeState>> {
        let is_installed = value_in_parent(connection, HAND_OVER_EXPRESSION).await?;
        let has_running_addon = is_installed == Value::Bool(true);
        if !has_running_addon {
            return Ok(None);
        }
        let Some(saved) = self.evaluate_woken(SAVE_EXPRESSION).await? else {
            return Ok(None);
        };
        // Handed over already: putting them back again would revive one the new build cleared
        let saved = serde_json::from_value::<RuntimeState>(saved)?.without_alarms();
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
