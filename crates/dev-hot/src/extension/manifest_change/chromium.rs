//! What Chromium takes live: the defaults of the toolbar button and panels, set through the
//! extension's own APIs, and the shortcuts of its commands, set through the extensions page.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::extension::manifest_change::{changed_keys, ManifestKey, Surface};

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

/// One default handed to the running extension, `from` what the loaded manifest says `to` what
/// the build says. A value the extension set itself since is kept.
#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Update {
    /// `action.setTitle`.
    Title {
        /// The loaded default.
        from: Option<String>,
        /// The built one.
        to: Option<String>,
    },
    /// `action.setPopup`.
    Popup {
        /// The loaded default.
        from: Option<String>,
        /// The built one.
        to: Option<String>,
    },
    /// `action.setIcon`.
    Icon {
        /// The built paths.
        to: Value,
    },
    /// `sidePanel.setOptions`.
    PanelPath {
        /// The loaded default.
        from: String,
        /// The built one.
        to: String,
    },
    /// Opera's `opr.sidebarAction.setTitle`.
    SidebarTitle {
        /// The loaded default.
        from: Option<String>,
        /// The built one.
        to: Option<String>,
    },
    /// Opera's `opr.sidebarAction.setPanel`.
    SidebarPanel {
        /// The loaded default.
        from: Option<String>,
        /// The built one.
        to: Option<String>,
    },
}

/// A command's shortcut, as the extensions page sets it; empty for none.
#[derive(Debug, PartialEq, Serialize)]
pub struct Shortcut {
    /// The command's name.
    pub command: String,
    /// The loaded suggestion.
    pub from: String,
    /// The built one.
    pub to: String,
}

/// Everything a manifest change takes to apply.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// Evaluated in the background.
    pub updates: Vec<Update>,
    /// Evaluated on the extensions page.
    pub shortcuts: Vec<Shortcut>,
}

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

/// How to apply what `built` changed to an extension loaded with `loaded`, or none when part of
/// it takes a reload.
pub fn plan(loaded: &Value, built: &Value) -> Option<Plan> {
    let mut plan = Plan::default();
    for key in changed_keys(loaded, built)? {
        let name = serde_json::to_value(key).ok()?;
        let name = name.as_str()?;
        let (before, after) = (loaded.get(name)?, built.get(name)?);
        match key {
            ManifestKey::Action | ManifestKey::BrowserAction => {
                button(before, after, &mut plan.updates)?;
            }
            ManifestKey::SidePanel => side_panel(before, after, &mut plan.updates)?,
            ManifestKey::SidebarAction => sidebar(before, after, &mut plan.updates)?,
            ManifestKey::Commands => commands(before, after, &mut plan.shortcuts)?,
            ManifestKey::PageAction
            | ManifestKey::Omnibox
            | ManifestKey::DevtoolsPage
            | ManifestKey::ContentScripts
            | ManifestKey::Permissions
            | ManifestKey::OptionalPermissions
            | ManifestKey::HostPermissions
            | ManifestKey::ChromeUrlOverrides => return None,
        }
    }
    Some(plan)
}

fn button(before: &Value, after: &Value, updates: &mut Vec<Update>) -> Option<()> {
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

fn side_panel(before: &Value, after: &Value, updates: &mut Vec<Update>) -> Option<()> {
    let (before, after) = (Surface::read(before)?, Surface::read(after)?);
    let is_rest_same = before.other == after.other;
    if !is_rest_same {
        return None;
    }
    updates.push(Update::PanelPath {
        from: before.default_path?,
        to: after.default_path?,
    });
    Some(())
}

fn sidebar(before: &Value, after: &Value, updates: &mut Vec<Update>) -> Option<()> {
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
fn commands(before: &Value, after: &Value, shortcuts: &mut Vec<Shortcut>) -> Option<()> {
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
