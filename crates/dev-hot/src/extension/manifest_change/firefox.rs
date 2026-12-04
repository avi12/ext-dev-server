//! What Firefox takes live, applied in its parent process to the loaded add-on.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::extension::manifest_change::{changed_keys, ManifestKey, Surface};

/// The keys of what `built` changed to apply to an add-on loaded with `loaded`, or none when part
/// of it takes a reinstall.
pub fn plan(loaded: &Value, built: &Value) -> Option<BTreeSet<ManifestKey>> {
    let keys = changed_keys(loaded, built)?;
    let is_every_key_live = keys.iter().all(|key| is_live(*key, loaded, built));
    is_every_key_live.then_some(keys)
}

fn is_live(key: ManifestKey, loaded: &Value, built: &Value) -> bool {
    let Ok(Value::String(name)) = serde_json::to_value(key) else {
        return false;
    };
    let (before, after) = (loaded.get(&name), built.get(&name));
    // A key's API is made as the add-on loads, so one that comes or goes takes a reinstall
    let is_in_both = before.is_some() && after.is_some();
    match key {
        ManifestKey::Action
        | ManifestKey::BrowserAction
        | ManifestKey::PageAction
        | ManifestKey::SidebarAction => is_only_defaults(before, after),
        ManifestKey::Commands
        | ManifestKey::Omnibox
        | ManifestKey::DevtoolsPage
        | ManifestKey::ChromeUrlOverrides => is_in_both,
        ManifestKey::ContentScripts
        | ManifestKey::Permissions
        | ManifestKey::OptionalPermissions
        | ManifestKey::HostPermissions => true,
        ManifestKey::SidePanel => false,
    }
}

/// Whether only the title, popup, panel or icon differ. A removed icon takes a reinstall.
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
