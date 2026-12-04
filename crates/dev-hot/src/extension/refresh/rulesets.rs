//! The manifest's `declarativeNetRequest` static rulesets, which the browser indexes once as it
//! loads the extension. A project that asks has a rebuilt one stand in as session rules, set from
//! the extension's own background with the permission the extension already has.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::Result;

/// The first id of the session rules standing in for static ones, far above the ids an extension
/// gives its own.
const STAND_IN_ID_BASE: u32 = 1_000_000_000;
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
    resources
        .filter_map(|resource| {
            let path = resource.path.trim_start_matches("./");
            let file = path.trim_start_matches('/');
            let text = std::fs::read_to_string(output_directory.join(file)).ok()?;
            let rules = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
            Some(Ruleset {
                id: resource.id,
                file: file.to_owned(),
                rules,
            })
        })
        .collect()
}

/// Run in the background: puts the rules of `rulesets` in place of the static ones as session
/// rules, for those the browser has enabled or that are in `replaced` already, and answers with
/// their ids. The rules are added before the static ruleset is disabled, so a rejected rule changes
/// nothing.
pub fn stand_in_expression(rulesets: &[&Ruleset], replaced: &BTreeSet<String>) -> Result<String> {
    let rulesets = serde_json::to_string(rulesets)?;
    let replaced = serde_json::to_string(replaced)?;
    Ok(format!(
        r"(async () => {{
  const api = {RULES_API};
  const enabled = new Set(await api.getEnabledRulesets());
  const replaced = new Set({replaced});
  const standing = {rulesets}.filter(({{ id }}) => replaced.has(id) || enabled.has(id));
  const own = (await api.getSessionRules()).map(({{ id }}) => id).filter(id => id >= {STAND_IN_ID_BASE});
  const addRules = standing.flatMap(({{ rules }}) => rules).map((rule, i) => ({{ ...rule, id: {STAND_IN_ID_BASE} + i }}));
  await api.updateSessionRules({{ removeRuleIds: own, addRules }});
  const ids = standing.map(({{ id }}) => id);
  await api.updateEnabledRulesets({{ disableRulesetIds: ids }});
  return ids;
}})()"
    ))
}

/// Run in the background before a reload: takes the stand-ins out and enables the rulesets in
/// `replaced` again, since Firefox carries both across its reinstall. Chromium can't enable a
/// ruleset whose file changed since it was indexed, and its reload enables the manifest's anyway.
pub fn restore_expression(replaced: &BTreeSet<String>) -> Result<String> {
    let replaced = serde_json::to_string(replaced)?;
    Ok(format!(
        r"(async () => {{
  const api = {RULES_API};
  const own = (await api.getSessionRules()).map(({{ id }}) => id).filter(id => id >= {STAND_IN_ID_BASE});
  await api.updateSessionRules({{ removeRuleIds: own }});
  await api.updateEnabledRulesets({{ enableRulesetIds: {replaced} }}).catch(() => {{}});
  return true;
}})()"
    ))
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
            rules: Vec::new(),
        };
        let asked = PageRefresh {
            swap: Arc::new(SwapSettings {
                in_place: InPlace {
                    should_apply_locales: true,
                    should_apply_rulesets: true,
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
