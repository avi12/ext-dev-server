//! What Firefox takes live: everything but a key that makes the build another kind of add-on, or
//! another add-on altogether. Applied in its parent process to the loaded add-on.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::extension::manifest_change::{changed_names, ManifestKey, Surface};

/// Keys that make a theme or an experiment of the add-on, which it is installed as.
const INSTALL_ONLY_KEYS: [&str; 3] = ["theme", "theme_experiment", "experiment_apis"];
/// Keys an add-on's policy is made with, which nothing changes afterwards.
const POLICY_KEYS: [&str; 5] = [
    "background",
    "content_security_policy",
    "manifest_version",
    "sandbox",
    "web_accessible_resources",
];
const BACKGROUND_KEY: &str = "background";
const PERMISSIONS_KEY: &str = "permissions";
/// Where the add-on id is, under each name Firefox reads it by.
const ID_POINTERS: [&str; 2] = [
    "/browser_specific_settings/gecko/id",
    "/applications/gecko/id",
];

/// What to apply to the loaded add-on.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Plan<'manifest> {
    /// Every key that differs, those a running extension never reads aside.
    pub changed: BTreeSet<&'manifest str>,
    /// Buttons and sidebars differing in their defaults alone, which keep what the extension set
    /// at runtime; any other changed key's part of Firefox is made anew.
    pub redefaulted: BTreeSet<&'manifest str>,
    /// Whether a key held by the add-on's policy changed, so a new policy takes its place.
    #[serde(rename = "isPolicyRemade")]
    pub is_policy_remade: bool,
    /// Whether the background has to start again to see the change.
    #[serde(skip)]
    pub is_restart_needed: bool,
}

/// How to apply what `built` changed to an add-on loaded with `loaded`, or none when it takes a
/// reinstall.
pub fn plan<'manifest>(
    loaded: &'manifest Value,
    built: &'manifest Value,
) -> Option<Plan<'manifest>> {
    let changed = changed_names(loaded, built)?;
    let is_another_addon = addon_id(loaded) != addon_id(built);
    let is_install_only = changed.iter().any(|name| INSTALL_ONLY_KEYS.contains(name));
    let is_out_of_reach = is_another_addon || is_install_only;
    if is_out_of_reach {
        return None;
    }
    let redefaulted = changed
        .iter()
        .copied()
        .filter(|name| is_button(name) && is_only_defaults(loaded.get(name), built.get(name)))
        .collect();
    let is_policy_remade = changed.iter().any(|name| POLICY_KEYS.contains(name));
    // A background sees a part that came or went, or other permissions, once it starts again,
    // and one left under the old policy is out of the devtools' reach
    let is_any_coming_or_going = changed
        .iter()
        .any(|name| loaded.get(*name).is_some() != built.get(*name).is_some());
    let is_permitted_anew = changed.contains(PERMISSIONS_KEY);
    let is_restart_needed = is_policy_remade || is_permitted_anew || is_any_coming_or_going;
    let has_background = |manifest: &Value| manifest.get(BACKGROUND_KEY).is_some();
    // Without one on both sides there is nothing to end: it starts or stops with its key
    let has_background_to_restart = has_background(loaded) && has_background(built);
    Some(Plan {
        changed,
        redefaulted,
        is_policy_remade,
        is_restart_needed: is_restart_needed && has_background_to_restart,
    })
}

fn addon_id(manifest: &Value) -> Option<&Value> {
    ID_POINTERS
        .iter()
        .find_map(|pointer| manifest.pointer(pointer))
}

fn is_button(name: &str) -> bool {
    matches!(
        ManifestKey::deserialize(Value::String(name.to_owned())),
        Ok(ManifestKey::Action
            | ManifestKey::BrowserAction
            | ManifestKey::PageAction
            | ManifestKey::SidebarAction)
    )
}

/// Whether the key is in both manifests and only its title, popup, panel or icon differ. A removed
/// icon is not a default that can be handed over.
fn is_only_defaults(before: Option<&Value>, after: Option<&Value>) -> bool {
    let (Some(before), Some(after)) = (
        before.and_then(Surface::read),
        after.and_then(Surface::read),
    ) else {
        return false;
    };
    let is_icon_removed = before.default_icon.is_some() && after.default_icon.is_none();
    before.other == after.other && !is_icon_removed
}
