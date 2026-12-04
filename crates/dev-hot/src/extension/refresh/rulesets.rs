//! The manifest's `declarativeNetRequest` static rulesets, which the browser indexes once as it
//! loads the extension. A rebuilt one stands in as session rules, set with the permission the
//! extension already has. The extension's own contexts are hooked so that switching such a ruleset
//! on or off, one that was off when it was rebuilt included, switches its stand-in.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::Result;

/// The first id of the session rules standing in for static ones, far above the ids an extension
/// gives its own.
const STAND_IN_ID_BASE: usize = 1_000_000_000;
/// The ids kept for one ruleset's stand-in.
const STAND_IN_ID_SPAN: usize = 1_000_000;
/// How many session rules a browser takes, which all stand-ins have to fit in.
const MAX_SESSION_RULES: usize = 5000;
/// The extension's `declarativeNetRequest`, under the namespace whose calls answer with promises.
const RULES_API: &str = "(globalThis.browser ?? chrome).declarativeNetRequest";

/// One static ruleset as built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ruleset {
    /// Its id in the manifest.
    pub id: String,
    /// The output file, as the changed files name it.
    #[serde(skip)]
    pub file: String,
    /// Where the ids of the session rules standing in for it start.
    pub base: usize,
    /// Its rules, as written.
    pub rules: Vec<Map<String, Value>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DeclaredRules {
    declarative_net_request: RuleResources,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RuleResources {
    rule_resources: Vec<RuleResource>,
}

#[derive(Deserialize)]
struct RuleResource {
    id: String,
    path: String,
}

/// The rulesets `manifest` declares, read from the build. One that can't be read or parsed is left
/// out, so a change to it reloads the extension and the browser says what is wrong with it.
pub(super) fn read_rulesets(output_directory: &Path, manifest: &Value) -> Vec<Ruleset> {
    let Ok(declared) = DeclaredRules::deserialize(manifest) else {
        return Vec::new();
    };
    let resources = declared.declarative_net_request.rule_resources.into_iter();
    let rulesets: Vec<Ruleset> = resources
        .enumerate()
        .filter_map(|(i_ruleset, resource)| {
            let path = resource.path.trim_start_matches("./");
            let file = path.trim_start_matches('/');
            let text = std::fs::read_to_string(output_directory.join(file)).ok()?;
            let rules = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
            Some(Ruleset {
                id: resource.id,
                file: file.to_owned(),
                base: STAND_IN_ID_BASE + i_ruleset * STAND_IN_ID_SPAN,
                rules,
            })
        })
        .collect();
    // More rules than a browser takes could not stand in, so a change to them reloads
    let total: usize = rulesets.iter().map(|ruleset| ruleset.rules.len()).sum();
    let is_over_limit = total > MAX_SESSION_RULES;
    if is_over_limit {
        return Vec::new();
    }
    rulesets
}

/// Called with the rebuilt rulesets by id: hooks this context's `declarativeNetRequest` so that
/// each is listed, enabled and disabled through the session rules standing in for it. Calling it
/// again takes the newer rules.
const HOOK: &str = r"(table => {
  const api = (globalThis.browser ?? globalThis.chrome)?.declarativeNetRequest;
  if (!api?.updateSessionRules) return;
  api.devTable = table;
  if (api.devStandIns) return;
  const listed = api.getEnabledRulesets.bind(api);
  const update = api.updateEnabledRulesets.bind(api);
  const isIn = ({ base }) => ({ id }) => id >= base && id < base + __SPAN__;
  const standing = async () => {
    const rules = await api.getSessionRules();
    return Object.entries(api.devTable).filter(([, set]) => rules.some(isIn(set))).map(([id]) => id);
  };
  const put = async (id, isOn) => {
    const set = api.devTable[id];
    const removeRuleIds = (await api.getSessionRules()).filter(isIn(set)).map(rule => rule.id);
    const addRules = isOn ? set.rules.map((rule, i) => ({ ...rule, id: set.base + i })) : [];
    await api.updateSessionRules({ removeRuleIds, addRules });
  };
  api.devStandIns = {
    // The ruleset as built stands in for the browser's copy, where that one or an earlier stand-in
    // is on
    replace: async ids => {
      const on = new Set([...await listed(), ...await standing()]);
      const replaced = ids.filter(id => id in api.devTable && on.has(id));
      for (const id of replaced) {
        await put(id, true);
      }
      await update({ disableRulesetIds: replaced });
      return replaced;
    },
    // Gives the browser its own rulesets back
    restore: async () => {
      const on = await standing();
      for (const id of on) {
        await put(id, false);
      }
      await update({ enableRulesetIds: on }).catch(() => {});
    }
  };
  const withCallback = (outcome, callback) => callback ? void outcome.then(callback) : outcome;
  api.getEnabledRulesets = callback => withCallback(
    Promise.all([listed(), standing()]).then(([own, ids]) => [...new Set([...own, ...ids])]),
    callback
  );
  api.updateEnabledRulesets = (options, callback) => withCallback((async () => {
    const { enableRulesetIds = [], disableRulesetIds = [] } = options;
    const isOwn = id => !(id in api.devTable);
    await update({ enableRulesetIds: enableRulesetIds.filter(isOwn), disableRulesetIds: disableRulesetIds.filter(isOwn) });
    for (const id of disableRulesetIds.filter(id => !isOwn(id))) {
      await put(id, false);
    }
    for (const id of enableRulesetIds.filter(id => !isOwn(id))) {
      await put(id, true);
      await update({ disableRulesetIds: [id] });
    }
  })(), callback);
})";

/// The statements that hook a context for the rebuilt `rulesets`, on one line.
pub fn hook_expression(rulesets: &[&Ruleset]) -> Result<String> {
    let table: BTreeMap<&str, &Ruleset> = rulesets
        .iter()
        .map(|ruleset| (ruleset.id.as_str(), *ruleset))
        .collect();
    let hook = HOOK.replace("__SPAN__", &STAND_IN_ID_SPAN.to_string());
    let lines: Vec<&str> = hook
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("//"))
        .collect();
    Ok(format!(
        "{}({})",
        lines.join(" "),
        serde_json::to_string(&table)?
    ))
}

/// Run in the background: has the stand-ins of the rulesets `ids` take their latest rules, where
/// the rulesets are on, and answers with those. One that is off takes them as it is switched on.
pub fn stand_in_expression(rulesets: &[&Ruleset], ids: &[&str]) -> Result<String> {
    let hook = hook_expression(rulesets)?;
    let ids = serde_json::to_string(ids)?;
    Ok(format!(
        "(async () => {{ {hook}; return await {RULES_API}.devStandIns.replace({ids}); }})()"
    ))
}

/// Run in the background before a reload: takes the stand-ins out and enables their rulesets
/// again, since Firefox carries both across its reinstall.
pub fn restore_expression() -> String {
    format!("(async () => {{ await {RULES_API}?.devStandIns?.restore(); return true; }})()")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use std::sync::Arc;

    use crate::continuity::swap::{InPlace, SwapSettings};
    use crate::extension::refresh::rulesets::*;
    use crate::extension::refresh::PageRefresh;

    #[test]
    fn load_time_files_swap_only_when_the_project_asks() {
        let ruleset = Ruleset {
            id: "a".to_owned(),
            file: "rules.json".to_owned(),
            base: STAND_IN_ID_BASE,
            rules: Vec::new(),
        };
        let asked = PageRefresh {
            swap: Arc::new(SwapSettings {
                in_place: InPlace {
                    should_apply_locales: true,
                    should_apply_rulesets: true,
                    is_build_read_only: false,
                },
                ..SwapSettings::default()
            }),
            rulesets: vec![ruleset],
            ..PageRefresh::default()
        };
        let unasked = PageRefresh {
            loaded_files: std::iter::once("rules.json".to_owned()).collect(),
            ..PageRefresh::default()
        };
        for file in ["_locales/en/messages.json", "rules.json"] {
            assert!(asked.is_swappable(file, false, 0));
            assert!(!unasked.is_swappable(file, false, 0));
        }
    }

    #[test]
    fn declared_rulesets_are_read_and_unreadable_ones_left_out() -> Result<()> {
        let root = std::env::temp_dir().join(format!("dev-rulesets-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join("rules.json"), r#"[{"id": 1}]"#)?;
        std::fs::write(root.join("broken.json"), "[")?;
        let manifest = json!({ "declarative_net_request": { "rule_resources": [
            { "id": "a", "enabled": true, "path": "/rules.json" },
            { "id": "b", "enabled": true, "path": "broken.json" }
        ] } });
        let rulesets = read_rulesets(&root, &manifest);
        std::fs::remove_dir_all(&root)?;
        let ids: Vec<(&str, &str, usize)> = rulesets
            .iter()
            .map(|set| (set.id.as_str(), set.file.as_str(), set.rules.len()))
            .collect();
        assert_eq!(ids, [("a", "rules.json", 1)]);
        assert_eq!(read_rulesets(&root, &json!({})), Vec::new());
        Ok(())
    }
}
