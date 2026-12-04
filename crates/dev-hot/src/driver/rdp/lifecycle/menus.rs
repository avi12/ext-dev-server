//! The add-on's menus. Firefox drops an event page's persisted ones on a version change alone, so a
//! reinstall of the same version, or a restarted background, brings back menus the new build no
//! longer makes, and refuses to make the others again under their id. A persistent background's
//! are held in memory alone, and go with it. Either way they are read and cleared first; a build
//! that then makes none, as one that makes them on a first install only, gets them back.

use std::time::Duration;

use serde_json::Value;
use tokio::time::{sleep, Instant};

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::RdpClient;
use crate::error::Result;

/// Clears the running add-on's menus and answers them. They are also left in the parent
/// process, for the add-on to take back should the install fail and leave it running.
const CLEAR_EXPRESSION: &str = r#"(async () => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.id === __OWN_ADDON__)?.extension;
  const { ExtensionMenus } = ChromeUtils.importESModule("resource://gre/modules/ExtensionMenus.sys.mjs");
  if (!extension) return [];
  let menus;
  try {
    menus = [...ExtensionMenus.getMenus(extension).values()].map(menu => ({ ...menu }));
  } catch {
    return [];
  }
  if (!menus.length) return menus;
  Cu.getGlobalForObject(Services)[Symbol.for("ext-dev-server.menus")] = { extension, menus };
  ExtensionMenus.deleteAllMenus(extension);
  if (!ExtensionMenus.shouldPersistMenus(extension)) return menus;
  await ExtensionMenus._getStoreForTesting().updatePersistedMenus(extension.id, extension.version, new Map());
  return menus;
})()"#;

/// Whether the running add-on has made a menu; an add-on still running after a failed install
/// gets its own back instead.
const HAS_MENUS_EXPRESSION: &str = r#"(() => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.id === __OWN_ADDON__)?.extension;
  const { ExtensionMenus } = ChromeUtils.importESModule("resource://gre/modules/ExtensionMenus.sys.mjs");
  const cleared = Cu.getGlobalForObject(Services)[Symbol.for("ext-dev-server.menus")];
  if (!extension) return false;
  if (cleared?.extension === extension) {
    for (const menu of cleared.menus) ExtensionMenus.addMenu(extension, menu);
    return true;
  }
  try {
    return ExtensionMenus.getMenus(extension).size > 0;
  } catch {
    return false;
  }
})()"#;

/// Forgets the menus kept for an add-on that stays, once its background is replaced: the new one
/// has to make its own.
const FORGET_EXPRESSION: &str =
    r#"delete Cu.getGlobalForObject(Services)[Symbol.for("ext-dev-server.menus")]"#;

/// Makes the `__MENUS__` again, in the background.
const CREATE_EXPRESSION: &str = r#"(async () => {
  const api = browser.menus ?? browser.contextMenus;
  // Firefox numbered the menus a persistent background gave no id, and numbers them anew
  const renumbered = new Map();
  for (const menu of __MENUS__) {
    const properties = Object.fromEntries(Object.entries(menu).filter(([, value]) => value !== null));
    const { id } = properties;
    if (typeof id === "number") delete properties.id;
    if (renumbered.has(properties.parentId)) properties.parentId = renumbered.get(properties.parentId);
    await new Promise(resolve => {
      renumbered.set(id, api.create(properties, () => {
        void browser.runtime.lastError;
        resolve();
      }));
    });
  }
  return true;
})()"#;

/// How long a new build has to make a menu of its own, and how often it is asked.
const SETTLE_TIME: Duration = Duration::from_millis(1500);
const SETTLE_DELAY: Duration = Duration::from_millis(100);

/// Before an install: clears the persisted menus, and answers them.
pub(in crate::driver::rdp) async fn clear(connection: &Connection) -> Result<Vec<Value>> {
    let cleared = value_in_parent(connection, CLEAR_EXPRESSION).await?;
    Ok(cleared.as_array().cloned().unwrap_or_default())
}

/// After a background restart: the cleared menus are no longer the running add-on's to take back.
pub(in crate::driver::rdp) async fn forget_fallback(connection: &Connection) -> Result<()> {
    value_in_parent(connection, FORGET_EXPRESSION).await?;
    Ok(())
}

impl RdpClient {
    /// After an install or a restart: gives the `cleared` menus back to an add-on that makes none.
    pub(in crate::driver::rdp) async fn restore_menus(&self, cleared: Vec<Value>) -> Result<()> {
        if cleared.is_empty() {
            return Ok(());
        }
        // The new background starts, and its listeners run, on its own time
        self.evaluate_woken("true").await?;
        let deadline = Instant::now() + SETTLE_TIME;
        let mut is_settling = true;
        while is_settling {
            let connection = Connection::open(self.port).await?;
            let answer = value_in_parent(&connection, HAS_MENUS_EXPRESSION).await?;
            let has_menus = answer == Value::Bool(true);
            if has_menus {
                return Ok(());
            }
            sleep(SETTLE_DELAY).await;
            is_settling = Instant::now() < deadline;
        }
        let menus = Value::Array(cleared).to_string();
        let expression = CREATE_EXPRESSION.replace("__MENUS__", &menus);
        self.evaluate_woken(&expression).await?;
        tracing::info!("kept the menus the new build did not make itself");
        Ok(())
    }
}
