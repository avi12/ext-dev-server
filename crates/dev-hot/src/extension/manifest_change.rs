//! What a rebuilt manifest changes, and which of it a browser takes without loading the
//! extension again. Each engine plans its own way ([`chromium`], [`firefox`]); a plan that can't
//! cover every changed key is none at all, so the extension is reloaded.

pub mod chromium;
pub mod firefox;

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::extension::refresh::DESCRIPTIVE_MANIFEST_KEYS;

/// Starts the id of every content script the server registers itself, which are neither the
/// extension's to keep across a reload nor to swap as its own.
macro_rules! own_registration_prefix {
    () => {
        "ext-dev-server:"
    };
}
pub(crate) use own_registration_prefix;

/// A manifest key some browser takes live. A change to any other one reloads the extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestKey {
    /// The toolbar button in Manifest V3.
    Action,
    /// The toolbar button in Manifest V2.
    BrowserAction,
    /// Firefox's address bar button.
    PageAction,
    /// The sidebar of Firefox and Opera.
    SidebarAction,
    /// Chromium's side panel.
    SidePanel,
    /// The keyboard shortcuts.
    Commands,
    /// The address bar keyword.
    Omnibox,
    /// The `DevTools` page.
    DevtoolsPage,
    /// The declared content scripts.
    ContentScripts,
    /// The API permissions, with Manifest V2's origins.
    Permissions,
    /// What the extension may ask for later.
    OptionalPermissions,
    /// Manifest V3's origins.
    HostPermissions,
    /// The browser pages the extension replaces.
    ChromeUrlOverrides,
}

/// A button or panel key, split into the defaults a running extension can be handed and the rest.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Surface {
    default_title: Option<String>,
    default_popup: Option<String>,
    default_panel: Option<String>,
    default_icon: Option<Value>,
    default_path: Option<String>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

impl Surface {
    fn read(value: &Value) -> Option<Self> {
        Self::deserialize(value).ok()
    }
}

/// The names of the keys that differ between the two manifests, those a running extension never
/// reads aside.
fn changed_names<'manifest>(
    loaded: &'manifest Value,
    built: &'manifest Value,
) -> Option<BTreeSet<&'manifest str>> {
    let loaded = loaded.as_object()?;
    let built = built.as_object()?;
    let names = loaded
        .keys()
        .chain(built.keys())
        .map(String::as_str)
        .filter(|name| !DESCRIPTIVE_MANIFEST_KEYS.contains(name))
        .filter(|name| loaded.get(*name) != built.get(*name))
        .collect();
    Some(names)
}

/// The keys that differ, none when one of them is not a key Chromium takes live.
fn changed_keys(loaded: &Value, built: &Value) -> Option<BTreeSet<ManifestKey>> {
    changed_names(loaded, built)?
        .into_iter()
        .map(|name| ManifestKey::deserialize(Value::String(name.to_owned())).ok())
        .collect()
}

/// Every string of `value`, a path's leading slash aside.
fn strings<'value>(value: &'value Value, into: &mut BTreeSet<&'value str>) {
    match value {
        Value::String(text) => {
            into.insert(text.trim_start_matches('/'));
        }
        Value::Array(items) => items.iter().for_each(|item| strings(item, into)),
        Value::Object(keys) => keys.values().for_each(|item| strings(item, into)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// What `built` names and `loaded` didn't: files the browser never took in, so they need no
/// reload once the manifest naming them is applied.
pub fn newly_named(loaded: &Value, built: &Value) -> BTreeSet<String> {
    let mut before = BTreeSet::new();
    strings(loaded, &mut before);
    let mut after = BTreeSet::new();
    strings(built, &mut after);
    after
        .difference(&before)
        .map(|text| (*text).to_owned())
        .collect()
}

#[cfg(test)]
mod tests;
