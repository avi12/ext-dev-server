//! The runtime state Firefox drops with the add-on it replaces: `storage.session`, alarms,
//! registered content and user scripts, and `declarativeNetRequest`'s session rules and enabled
//! rulesets. `storage.session` is handed over in the parent process before the new build's first
//! script; the rest goes through the extension's own APIs, in the background it replaces and then
//! in the new one.

use std::time::Duration;

use serde_json::Value;
use tokio::time::sleep;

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

/// The state the extension's APIs list, in the background. Rulesets are kept as what differs from
/// the manifest, so a build that changes which ones are on by default is not overruled.
const SAVE_EXPRESSION: &str = r"(async () => {
  const rules = browser.declarativeNetRequest;
  const byDefault = (browser.runtime.getManifest().declarative_net_request?.rule_resources ?? [])
    .filter(ruleset => ruleset.enabled)
    .map(ruleset => ruleset.id);
  const enabled = await rules?.getEnabledRulesets() ?? byDefault;
  return {
    alarms: await browser.alarms?.getAll() ?? [],
    scripts: await browser.scripting?.getRegisteredContentScripts() ?? [],
    worlds: await browser.userScripts?.getWorldConfigurations?.() ?? [],
    userScripts: await browser.userScripts?.getScripts?.() ?? [],
    rules: await rules?.getSessionRules() ?? [],
    enabled: enabled.filter(id => !byDefault.includes(id)),
    disabled: byDefault.filter(id => !enabled.includes(id))
  };
})()";

/// Puts back whatever of `__STATE__` the new background doesn't have by now, each item on its
/// own, since the new build may no longer allow it. Answers what was refused.
const RESTORE_EXPRESSION: &str = r#"(async () => {
  const saved = JSON.parse(__STATE__, (_, value) => value ?? undefined);
  const refused = [];
  const attempt = async (what, restore) => {
    try {
      await restore();
    } catch (error) {
      refused.push(what + ": " + error.message);
    }
  };
  const restoreMissing = async ({ kind, items, key, list, add }) => {
    if (!items.length) return;
    await attempt(kind, async () => {
      const present = new Set((await list()).map(item => item[key]));
      for (const item of items.filter(item => !present.has(item[key]))) {
        await attempt(kind + " " + item[key], () => add(item));
      }
    });
  };
  const { alarms, scripting, userScripts, declarativeNetRequest: rules } = browser;
  await restoreMissing({
    kind: "alarm", items: saved.alarms, key: "name", list: () => alarms.getAll(),
    add: ({ name, scheduledTime, periodInMinutes }) => alarms.create(name, { when: scheduledTime, periodInMinutes })
  });
  await restoreMissing({
    kind: "content script", items: saved.scripts, key: "id",
    list: () => scripting.getRegisteredContentScripts(),
    add: script => scripting.registerContentScripts([script])
  });
  await restoreMissing({
    kind: "user script world", items: saved.worlds, key: "worldId",
    list: () => userScripts.getWorldConfigurations(),
    add: world => userScripts.configureWorld({ ...world, worldId: world.worldId || undefined })
  });
  await restoreMissing({
    kind: "user script", items: saved.userScripts, key: "id", list: () => userScripts.getScripts(),
    add: script => userScripts.register([{ ...script, worldId: script.worldId || undefined }])
  });
  await restoreMissing({
    kind: "session rule", items: saved.rules, key: "id", list: () => rules.getSessionRules(),
    add: rule => rules.updateSessionRules({ addRules: [rule] })
  });
  if (saved.enabled.length || saved.disabled.length) {
    const declared = new Set((browser.runtime.getManifest().declarative_net_request?.rule_resources ?? [])
      .map(ruleset => ruleset.id));
    await attempt("rulesets", () => rules.updateEnabledRulesets({
      enableRulesetIds: saved.enabled.filter(id => declared.has(id)),
      disableRulesetIds: saved.disabled.filter(id => declared.has(id))
    }));
  }
  return refused;
})()"#;

/// How long the new build has to set up its own state before the missing rest is put back.
const SETTLE_TIME: Duration = Duration::from_secs(1);

/// Whether the saved state holds anything to put back through the extension's APIs.
fn has_items(saved: &Value) -> bool {
    let lists = saved
        .as_object()
        .into_iter()
        .flat_map(serde_json::Map::values);
    lists
        .filter_map(Value::as_array)
        .any(|items| !items.is_empty())
}

impl RdpClient {
    /// Before an install: hands `storage.session` over, and reads the rest from the running
    /// background, waking it if it sleeps. `None` when there is nothing to put back.
    pub(in crate::driver::rdp) async fn save_state(
        &self,
        connection: &mut Connection,
    ) -> Result<Option<Value>> {
        let is_installed = value_in_parent(connection, SESSION_EXPRESSION).await?;
        let has_running_addon = is_installed == Value::Bool(true);
        if !has_running_addon {
            return Ok(None);
        }
        let saved = self.evaluate_woken(SAVE_EXPRESSION).await?;
        Ok(saved.filter(has_items))
    }

    /// Puts the `saved` state back into the new background, once it is up.
    pub(in crate::driver::rdp) async fn restore_state(&self, saved: &Value) -> Result<()> {
        self.evaluate_woken("true").await?;
        sleep(SETTLE_TIME).await;
        // As a string literal, which `JSON.parse` takes
        let state = Value::String(saved.to_string()).to_string();
        let expression = RESTORE_EXPRESSION.replace("__STATE__", &state);
        let refused = self.evaluate_woken(&expression).await?.unwrap_or_default();
        for item in refused.as_array().into_iter().flatten() {
            tracing::warn!("not carried over the reload: {item}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::rdp::lifecycle::state::*;

    #[test]
    fn state_of_empty_lists_is_nothing_to_put_back() {
        assert!(!has_items(&json!({ "alarms": [], "rules": [] })));
        assert!(has_items(&json!({ "alarms": [], "rules": [{ "id": 1 }] })));
    }
}
