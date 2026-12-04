//! The runtime state both engines drop with the extension they replace, read and put back through
//! the extension's own APIs: alarms, registered content and user scripts, and
//! `declarativeNetRequest`'s session rules and enabled rulesets. It is saved in the background
//! being replaced and put back in the new one. `storage.session` goes separately, each engine
//! having its own way to hand it over before the new build's first script.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Result;
use crate::extension::manifest_change::own_registration_prefix;

/// How long the new build has to set up its own state before the missing rest is put back.
pub(crate) const SETTLE_TIME: Duration = Duration::from_secs(1);

/// The state the extension's APIs list, in the background. Rulesets are kept as what differs from
/// the manifest, so a build that changes which ones are on by default is not overruled. An API
/// that refuses to list holds nothing.
pub(crate) const SAVE_EXPRESSION: &str = concat!(
    r"(async () => {
  const api = globalThis.browser ?? globalThis.chrome;
  const listed = async read => {
    try {
      return await read() ?? [];
    } catch {
      return [];
    }
  };
  const rules = api.declarativeNetRequest;
  const byDefault = (api.runtime.getManifest().declarative_net_request?.rule_resources ?? [])
    .filter(ruleset => ruleset.enabled)
    .map(ruleset => ruleset.id);
  const enabled = await rules?.getEnabledRulesets() ?? byDefault;
  return {
    alarms: await listed(() => api.alarms?.getAll()),
    scripts: (await listed(() => api.scripting?.getRegisteredContentScripts()))
      .filter(script => !script.id.startsWith('",
    own_registration_prefix!(),
    r"')),
    worlds: await listed(() => api.userScripts?.getWorldConfigurations?.()),
    userScripts: await listed(() => api.userScripts?.getScripts?.()),
    rules: await listed(() => rules?.getSessionRules()),
    enabled: enabled.filter(id => !byDefault.includes(id)),
    disabled: byDefault.filter(id => !enabled.includes(id))
  };
})()"
);

/// Creates one saved alarm again in `alarms`.
const CREATE_ALARM: &str = r"(alarms, { name, scheduledTime, periodInMinutes, persistAcrossSessions }) =>
  alarms.create(name, {
    when: scheduledTime, periodInMinutes,
    ...(persistAcrossSessions === undefined ? {} : { persistAcrossSessions })
  })";

/// Creates `__ALARMS__` ahead of the new build's first read, and marks them as handed over, so
/// one the build clears itself is not put back later.
const ALARM_PRELUDE: &str = r";{
  const alarms = globalThis.chrome?.alarms;
  if (alarms) {
    for (const alarm of __ALARMS__) (__CREATE_ALARM__)(alarms, alarm);
    globalThis.__devAlarmsCarried = true;
  }
}";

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
  const api = globalThis.browser ?? globalThis.chrome;
  const { alarms, scripting, userScripts, declarativeNetRequest: rules } = api;
  await restoreMissing({
    kind: "alarm", items: globalThis.__devAlarmsCarried ? [] : saved.alarms, key: "name",
    list: () => alarms.getAll(), add: alarm => (__CREATE_ALARM__)(alarms, alarm)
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
    const declared = new Set((api.runtime.getManifest().declarative_net_request?.rule_resources ?? [])
      .map(ruleset => ruleset.id));
    await attempt("rulesets", () => rules.updateEnabledRulesets({
      enableRulesetIds: saved.enabled.filter(id => declared.has(id)),
      disableRulesetIds: saved.disabled.filter(id => declared.has(id))
    }));
  }
  return refused;
})()"#;

/// One alarm, as `alarms.getAll` tells it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Alarm {
    name: String,
    scheduled_time: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    period_in_minutes: Option<f64>,
    #[serde(
        rename = "persistAcrossSessions",
        skip_serializing_if = "Option::is_none"
    )]
    is_persisted: Option<bool>,
}

/// What [`SAVE_EXPRESSION`] lists, each item kept as the engine told it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct RuntimeState {
    alarms: Vec<Alarm>,
    scripts: Vec<Value>,
    worlds: Vec<Value>,
    user_scripts: Vec<Value>,
    rules: Vec<Value>,
    enabled: Vec<Value>,
    disabled: Vec<Value>,
}

impl RuntimeState {
    /// Whether there is nothing to put back.
    pub(crate) const fn is_empty(&self) -> bool {
        self.alarms.is_empty()
            && self.scripts.is_empty()
            && self.worlds.is_empty()
            && self.user_scripts.is_empty()
            && self.rules.is_empty()
            && self.enabled.is_empty()
            && self.disabled.is_empty()
    }

    /// This state with the alarms left to an engine that hands them over itself.
    pub(crate) fn without_alarms(self) -> Self {
        Self {
            alarms: Vec::new(),
            ..self
        }
    }

    /// Puts this state back in the new background, answering with what was refused, as a list of
    /// strings.
    pub(crate) fn restore_expression(&self) -> Result<String> {
        // As a string literal, which `JSON.parse` takes
        let state = serde_json::to_string(&serde_json::to_string(self)?)?;
        Ok(RESTORE_EXPRESSION
            .replace("__CREATE_ALARM__", CREATE_ALARM)
            .replace("__STATE__", &state))
    }

    /// Statements that create the alarms as the new background starts; nothing with none.
    pub(crate) fn alarm_prelude(&self) -> Result<String> {
        if self.alarms.is_empty() {
            return Ok(String::new());
        }
        Ok(ALARM_PRELUDE
            .replace("__CREATE_ALARM__", CREATE_ALARM)
            .replace("__ALARMS__", &serde_json::to_string(&self.alarms)?))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::continuity::state::*;

    #[test]
    fn alarms_are_created_before_the_first_statement() -> Result<()> {
        let alarm = json!({ "name": "tick", "scheduledTime": 5.0, "periodInMinutes": null });
        let state: RuntimeState = serde_json::from_value(json!({ "alarms": [alarm] }))?;
        let prelude = state.alarm_prelude()?;
        assert!(prelude.contains(r#"of [{"name":"tick","scheduledTime":5.0}]"#));
        assert_eq!(RuntimeState::default().alarm_prelude()?, "");
        Ok(())
    }

    #[test]
    fn state_of_empty_lists_is_nothing_to_put_back() -> Result<()> {
        let empty: RuntimeState = serde_json::from_value(json!({ "alarms": [], "rules": [] }))?;
        assert!(empty.is_empty());
        let kept: RuntimeState = serde_json::from_value(json!({ "userScripts": [{ "id": 1 }] }))?;
        assert!(!kept.is_empty());
        assert!(kept
            .restore_expression()?
            .contains(r#"\"userScripts\":[{\"id\":1}]"#));
        Ok(())
    }
}
