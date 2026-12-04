use serde_json::{json, Value};

use crate::extension::manifest_change::chromium::{Shortcut, Update};
use crate::extension::manifest_change::{chromium, firefox, newly_named, ManifestKey};

fn manifest() -> Value {
    json!({
        "name": "n",
        "version": "1",
        "action": { "default_title": "one", "default_popup": "a.html" },
        "commands": { "go": { "suggested_key": { "default": "Alt+Shift+Y" } } },
        "side_panel": { "default_path": "side.html" },
        "content_scripts": [{ "matches": ["https://a.b/*"], "js": ["a.js"] }]
    })
}

fn with(key: &str, value: Value) -> Value {
    let mut built = manifest();
    built[key] = value;
    built
}

#[test]
fn chromium_sets_the_changed_defaults() {
    let built = with(
        "action",
        json!({ "default_title": "two", "default_popup": "a.html" }),
    );
    let plan = chromium::plan(&manifest(), &built).unwrap();
    assert_eq!(
        plan.updates,
        [Update::Title {
            from: Some("one".into()),
            to: Some("two".into())
        }]
    );
}

#[test]
fn chromium_rebinds_a_command_but_reloads_for_a_new_one() {
    let rebound = with(
        "commands",
        json!({ "go": { "suggested_key": { "default": "Alt+Shift+U" } } }),
    );
    let plan = chromium::plan(&manifest(), &rebound).unwrap();
    assert_eq!(
        plan.shortcuts,
        [Shortcut {
            command: "go".into(),
            from: "Alt+Shift+Y".into(),
            to: "Alt+Shift+U".into()
        }]
    );
    let added = with("commands", json!({ "go": {}, "stop": {} }));
    assert_eq!(chromium::plan(&manifest(), &added), None);
}

#[test]
fn chromium_reloads_for_content_scripts_and_unknown_keys() {
    let scripts = with("content_scripts", json!([]));
    assert_eq!(chromium::plan(&manifest(), &scripts), None);
    let renamed = with("name", json!("other"));
    assert_eq!(chromium::plan(&manifest(), &renamed), None);
}

#[test]
fn firefox_applies_content_scripts_and_permissions() {
    let mut built = with("content_scripts", json!([]));
    built["permissions"] = json!(["bookmarks"]);
    built["version"] = json!("2");
    let keys = firefox::plan(&manifest(), &built).unwrap();
    assert!(keys
        .into_iter()
        .eq([ManifestKey::ContentScripts, ManifestKey::Permissions]));
}

#[test]
fn firefox_takes_a_new_icon_but_reinstalls_for_a_key_that_comes() {
    let icon = with(
        "action",
        json!({ "default_title": "one", "default_popup": "a.html", "default_icon": "i.png" }),
    );
    assert!(firefox::plan(&manifest(), &icon).is_some());
    assert_eq!(firefox::plan(&icon, &manifest()), None);
    let omnibox = with("omnibox", json!({ "keyword": "k" }));
    assert_eq!(firefox::plan(&manifest(), &omnibox), None);
}

#[test]
fn only_what_the_build_newly_names_is_new() {
    let built = with(
        "content_scripts",
        json!([{ "matches": ["https://a.b/*"], "js": ["/a.js", "b.js"] }]),
    );
    assert!(newly_named(&manifest(), &built).into_iter().eq(["b.js"]));
}
