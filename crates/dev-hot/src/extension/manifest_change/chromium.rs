//! What Chromium takes live: the defaults of the toolbar button and panels and added content
//! scripts, set through the extension's own APIs, and shortcuts and host permissions, set through
//! the extensions page. It reads a manifest once, so every other key takes a reload.

mod access;
mod surfaces;

use serde::Serialize;
use serde_json::Value;

pub use crate::extension::manifest_change::chromium::access::{HostChange, Registration};
use crate::extension::manifest_change::{changed_keys, ManifestKey};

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
    /// `sidePanel.setOptions` with a new path.
    PanelPath {
        /// The loaded default.
        from: String,
        /// The built one.
        to: String,
    },
    /// `sidePanel.setOptions` for a panel the loaded manifest didn't declare.
    PanelOpen {
        /// The built path.
        to: String,
    },
    /// `sidePanel.setOptions` turning off a panel the build no longer declares.
    PanelClose,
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
    /// Evaluated on the extensions page, and checked in the background.
    pub hosts: Vec<HostChange>,
    /// Evaluated in the background.
    pub registrations: Vec<Registration>,
}

/// How to apply what `built` changed to an extension loaded with `loaded`, or none when part of
/// it takes a reload.
pub fn plan(loaded: &Value, built: &Value) -> Option<Plan> {
    let mut plan = Plan::default();
    for key in changed_keys(loaded, built)? {
        let name = serde_json::to_value(key).ok()?;
        let name = name.as_str()?;
        let (before, after) = (loaded.get(name), built.get(name));
        match key {
            ManifestKey::Action | ManifestKey::BrowserAction => {
                surfaces::button(before?, after?, &mut plan.updates)?;
            }
            ManifestKey::SidePanel => {
                surfaces::side_panel(loaded, before, after, &mut plan.updates)?;
            }
            ManifestKey::SidebarAction => surfaces::sidebar(before?, after?, &mut plan.updates)?,
            ManifestKey::Commands => surfaces::commands(before?, after?, &mut plan.shortcuts)?,
            ManifestKey::HostPermissions => plan.hosts = access::hosts(loaded, built)?,
            ManifestKey::ContentScripts => {
                plan.registrations = access::added_scripts(loaded, built)?;
            }
            ManifestKey::PageAction
            | ManifestKey::Omnibox
            | ManifestKey::DevtoolsPage
            | ManifestKey::Permissions
            | ManifestKey::OptionalPermissions
            | ManifestKey::ChromeUrlOverrides => return None,
        }
    }
    Some(plan)
}
