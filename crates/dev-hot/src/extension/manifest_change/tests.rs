use serde_json::{json, Value};

use crate::extension::manifest_change::chromium::{HostChange, Shortcut, Update};
use crate::extension::manifest_change::{chromium, firefox, newly_named};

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
fn chromium_reloads_for_removed_content_scripts_and_unknown_keys() {
    let scripts = with("content_scripts", json!([]));
    assert_eq!(chromium::plan(&manifest(), &scripts), None);
    let renamed = with("name", json!("other"));
    assert_eq!(chromium::plan(&manifest(), &renamed), None);
}

#[test]
fn chromium_registers_added_content_scripts_with_the_scripting_permission() {
    let loaded = with("permissions", json!(["scripting"]));
    let mut built = loaded.clone();
    let added = json!({ "matches": ["https://c.d/*"], "js": ["b.js"], "run_at": "document_end" });
    built["content_scripts"].as_array_mut().unwrap().push(added);
    let plan = chromium::plan(&loaded, &built).unwrap();
    let registered = serde_json::to_value(plan.registrations).unwrap();
    assert_eq!(registered[0]["runAt"], "document_end");
    // Without the permission nothing can register
    let unpermitted = with("content_scripts", built["content_scripts"].clone());
    assert_eq!(chromium::plan(&manifest(), &unpermitted), None);
    // An entry with a key registering has no word for can't be kept
    built["content_scripts"][1]["include_globs"] = json!(["*x*"]);
    assert_eq!(chromium::plan(&loaded, &built), None);
}

#[test]
fn chromium_withholds_a_host_no_content_script_matches() {
    let loaded = with(
        "host_permissions",
        json!(["https://a.b/*", "https://c.d/*"]),
    );
    let mut built = loaded.clone();
    built["host_permissions"] = json!(["https://a.b/*", "https://e.f/*"]);
    let plan = chromium::plan(&loaded, &built).unwrap();
    let change = |pattern: &str, is_granted| HostChange {
        pattern: pattern.into(),
        is_granted,
    };
    assert_eq!(
        plan.hosts,
        [
            change("https://c.d/*", false),
            change("https://e.f/*", true)
        ]
    );
    // The manifest's content scripts still run on a.b, which withholding it would stop
    built["host_permissions"] = json!(["https://c.d/*"]);
    assert_eq!(chromium::plan(&loaded, &built), None);
}

#[test]
fn chromium_opens_and_closes_a_side_panel() {
    let built = with("permissions", json!(["sidePanel"]));
    let mut loaded = built.clone();
    loaded.as_object_mut().unwrap().remove("side_panel");
    let opened = chromium::plan(&loaded, &built).unwrap();
    assert_eq!(
        opened.updates,
        [Update::PanelOpen {
            to: "side.html".into()
        }]
    );
    let closed = chromium::plan(&built, &loaded).unwrap();
    assert_eq!(closed.updates, [Update::PanelClose]);
}

#[test]
fn firefox_applies_every_key_that_differs() {
    let mut loaded = manifest();
    loaded["background"] = json!({ "scripts": ["a.js"] });
    let mut built = loaded.clone();
    built["name"] = json!("other");
    built["content_scripts"] = json!([]);
    built["version"] = json!("2");
    let plan = firefox::plan(&loaded, &built).unwrap();
    assert!(plan.changed.iter().eq(&["content_scripts", "name"]));
    assert!(!plan.is_policy_remade);
    assert!(!plan.is_restart_needed);
}

#[test]
fn firefox_makes_a_new_policy_and_restarts_the_background_for_its_keys() {
    let mut loaded = manifest();
    loaded["background"] = json!({ "scripts": ["a.js"] });
    let mut built = loaded.clone();
    built["web_accessible_resources"] = json!([]);
    let plan = firefox::plan(&loaded, &built).unwrap();
    assert!(plan.is_policy_remade);
    assert!(plan.is_restart_needed);
    // A background that comes is started by its key, with none to end first
    let (before, after) = (manifest(), loaded.clone());
    let appearing = firefox::plan(&before, &after).unwrap();
    assert!(!appearing.is_restart_needed);
}

#[test]
fn firefox_keeps_a_button_whose_defaults_alone_differ() {
    let icon = with(
        "action",
        json!({ "default_title": "one", "default_popup": "a.html", "default_icon": "i.png" }),
    );
    let plain = manifest();
    let added = firefox::plan(&plain, &icon).unwrap();
    assert!(added.redefaulted.contains("action"));
    let removed = firefox::plan(&icon, &plain).unwrap();
    assert!(removed.redefaulted.is_empty());
}

#[test]
fn firefox_reinstalls_for_another_add_on_or_a_theme() {
    let renamed = with(
        "browser_specific_settings",
        json!({ "gecko": { "id": "other@x" } }),
    );
    assert_eq!(firefox::plan(&manifest(), &renamed), None);
    let theme = with("theme", json!({}));
    assert_eq!(firefox::plan(&manifest(), &theme), None);
}

#[test]
fn only_what_the_build_newly_names_is_new() {
    let built = with(
        "content_scripts",
        json!([{ "matches": ["https://a.b/*"], "js": ["/a.js", "b.js"] }]),
    );
    assert!(newly_named(&manifest(), &built).into_iter().eq(["b.js"]));
}
