//! The toolbar button, side panel, Opera's sidebar and the commands' shortcuts.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use crate::extension::manifest_change::chromium::{Shortcut, Update};
use crate::extension::manifest_change::Surface;

/// The platform whose `suggested_key` entry the browser reads.
const PLATFORM_KEY: &str = if cfg!(windows) {
    "windows"
} else if cfg!(target_os = "macos") {
    "mac"
} else {
    "linux"
};
/// The entry read when the platform has none.
const DEFAULT_PLATFORM_KEY: &str = "default";
/// The permission `sidePanel` takes.
const SIDE_PANEL_PERMISSION: &str = "sidePanel";

#[derive(Deserialize)]
struct Command {
    #[serde(default)]
    suggested_key: BTreeMap<String, String>,
    #[serde(flatten)]
    other: BTreeMap<String, Value>,
}

impl Command {
    fn shortcut(&self) -> String {
        let keys = &self.suggested_key;
        keys.get(PLATFORM_KEY)
            .or_else(|| keys.get(DEFAULT_PLATFORM_KEY))
            .cloned()
            .unwrap_or_default()
    }
}

pub(super) fn button(before: &Value, after: &Value, updates: &mut Vec<Update>) -> Option<()> {
    let (before, after) = (Surface::read(before)?, Surface::read(after)?);
    let is_rest_same = before.other == after.other && before.default_panel == after.default_panel;
    // A removed icon has no call that brings the browser's own back
    let is_icon_removed = before.default_icon.is_some() && after.default_icon.is_none();
    let is_out_of_reach = !is_rest_same || is_icon_removed;
    if is_out_of_reach {
        return None;
    }
    if let Some((from, to)) = changed(before.default_title, after.default_title) {
        updates.push(Update::Title { from, to });
    }
    if let Some((from, to)) = changed(before.default_popup, after.default_popup) {
        updates.push(Update::Popup { from, to });
    }
    if let Some((_, to)) = changed(before.default_icon, after.default_icon) {
        updates.push(Update::Icon { to: to? });
    }
    Some(())
}

/// A panel that changes its path, comes or goes. One that comes needs the permission the loaded
/// extension has, since a reload alone grants it.
pub(super) fn side_panel(
    loaded: &Value,
    before: Option<&Value>,
    after: Option<&Value>,
    updates: &mut Vec<Update>,
) -> Option<()> {
    let read = |value: Option<&Value>| value.map(Surface::read);
    let update = match (read(before), read(after)) {
        (Some(before), Some(after)) => {
            let (before, after) = (before?, after?);
            let is_rest_same = before.other == after.other;
            if !is_rest_same {
                return None;
            }
            Update::PanelPath {
                from: before.default_path?,
                to: after.default_path?,
            }
        }
        (None, Some(after)) => {
            let permissions = loaded.get("permissions").and_then(Value::as_array);
            let is_permitted = permissions
                .into_iter()
                .flatten()
                .any(|name| name == SIDE_PANEL_PERMISSION);
            if !is_permitted {
                return None;
            }
            Update::PanelOpen {
                to: after?.default_path?,
            }
        }
        (Some(_), None) => Update::PanelClose,
        (None, None) => return Some(()),
    };
    updates.push(update);
    Some(())
}

pub(super) fn sidebar(before: &Value, after: &Value, updates: &mut Vec<Update>) -> Option<()> {
    let (before, after) = (Surface::read(before)?, Surface::read(after)?);
    let is_rest_same = before.other == after.other && before.default_icon == after.default_icon;
    if !is_rest_same {
        return None;
    }
    if let Some((from, to)) = changed(before.default_title, after.default_title) {
        updates.push(Update::SidebarTitle { from, to });
    }
    if let Some((from, to)) = changed(before.default_panel, after.default_panel) {
        updates.push(Update::SidebarPanel { from, to });
    }
    Some(())
}

/// Both values, when they differ.
fn changed<T: PartialEq>(from: T, to: T) -> Option<(T, T)> {
    let is_changed = from != to;
    is_changed.then_some((from, to))
}

/// Only the shortcuts of the same commands: a command is added, removed or described anew by a
/// reload alone.
pub(super) fn commands(before: &Value, after: &Value, shortcuts: &mut Vec<Shortcut>) -> Option<()> {
    let read = |value: &Value| BTreeMap::<String, Command>::deserialize(value).ok();
    let (before, mut after) = (read(before)?, read(after)?);
    if !before.keys().eq(after.keys()) {
        return None;
    }
    for (name, old) in before {
        let new = after.remove(&name)?;
        let is_rest_same = old.other == new.other;
        if !is_rest_same {
            return None;
        }
        if let Some((from, to)) = changed(old.shortcut(), new.shortcut()) {
            shortcuts.push(Shortcut {
                command: name,
                from,
                to,
            });
        }
    }
    Some(())
}
