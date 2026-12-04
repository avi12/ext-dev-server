//! Reading the built manifest: its entries, its icons, and the stamp of the keys a running
//! extension reads.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;

use crate::extension::content_scripts::ContentScriptEntry;
use crate::extension::refresh::script::hash_of;
use crate::extension::refresh::PageRefresh;

/// The manifest in a build output.
pub const MANIFEST_FILE: &str = "manifest.json";

/// Manifest keys a running extension never reads, so changing them takes no reload.
pub(crate) const DESCRIPTIVE_MANIFEST_KEYS: [&str; 8] = [
    "version",
    "version_name",
    "description",
    "homepage_url",
    "author",
    "developer",
    // Both are read only as a store installs or updates an extension
    "minimum_chrome_version",
    "update_url",
];

/// Keys the browser adds to the manifest it reports to the extension.
const REPORTED_ONLY_KEYS: [&str; 1] = ["current_locale"];
/// Starts a manifest string the browser reports in the user's language.
const LOCALIZED_PREFIX: &str = "__MSG_";

/// The keys read from the manifest a [`PageRefresh`] keeps as it is, borrowed from it.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct ManifestView<'manifest> {
    pub(super) default_locale: Option<&'manifest str>,
    #[serde(borrow)]
    pub(super) permissions: Vec<&'manifest str>,
    #[serde(borrow)]
    pub(super) optional_permissions: Vec<&'manifest str>,
    #[serde(borrow)]
    pub(super) chrome_url_overrides: Option<UrlOverrides<'manifest>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct UrlOverrides<'manifest> {
    pub(super) newtab: Option<&'manifest str>,
}

#[derive(Deserialize)]
pub(super) struct Manifest {
    #[serde(default)]
    pub(super) content_scripts: Vec<ContentScriptEntry>,
    pub(super) background: Option<BackgroundEntry>,
    #[serde(default)]
    pub(super) icons: Value,
    /// The toolbar button: `action` in Manifest V3, one of the two others in V2.
    #[serde(default)]
    pub(super) action: Value,
    #[serde(default)]
    pub(super) browser_action: Value,
    #[serde(default)]
    pub(super) page_action: Value,
    pub(super) theme: Option<Value>,
}

impl Manifest {
    /// The images of the toolbar button, whichever key declares it.
    pub(super) fn action_icons(&self) -> impl Iterator<Item = String> + '_ {
        [&self.action, &self.browser_action, &self.page_action]
            .into_iter()
            .flat_map(|action| icon_paths(action.get("default_icon").unwrap_or(&Value::Null)))
    }
}

#[derive(Deserialize)]
pub(super) struct BackgroundEntry {
    /// Chromium's alone: Firefox's background page links the open tabs again on a reload.
    pub(super) service_worker: Option<String>,
    /// How the service worker is loaded.
    #[serde(default, rename = "type")]
    pub(super) kind: BackgroundKind,
    /// Firefox's background, in either manifest version.
    #[serde(default)]
    pub(super) scripts: Vec<String>,
    /// A background written as a page of its own.
    pub(super) page: Option<String>,
}

/// A service worker's `type`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum BackgroundKind {
    /// A classic script.
    #[default]
    Classic,
    /// An ES module, which imports others.
    Module,
}

/// An icon entry is one path or a map of sizes to paths.
pub(super) fn icon_paths(entry: &Value) -> impl Iterator<Item = String> + '_ {
    let paths: Box<dyn Iterator<Item = &Value>> = match entry {
        Value::Object(sizes) => Box::new(sizes.values()),
        single => Box::new(std::iter::once(single)),
    };
    paths.filter_map(Value::as_str).map(str::to_owned)
}

/// Whether `built` and `reported` say the same, a localized string in `built` matching whatever
/// the browser resolved it to and the order of object keys aside.
fn is_same_value(built: &Value, reported: &Value) -> bool {
    match (built, reported) {
        (Value::String(text), _) if text.starts_with(LOCALIZED_PREFIX) => true,
        (Value::Object(built), Value::Object(reported)) => {
            let keys: BTreeSet<&String> = built.keys().chain(reported.keys()).collect();
            keys.into_iter().all(|key| {
                let value_in = |object: &serde_json::Map<String, Value>| {
                    object.get(key).cloned().unwrap_or(Value::Null)
                };
                is_same_value(&value_in(built), &value_in(reported))
            })
        }
        (Value::Array(built), Value::Array(reported)) => {
            built.len() == reported.len()
                && built
                    .iter()
                    .zip(reported)
                    .all(|(built, reported)| is_same_value(built, reported))
        }
        _ => built == reported,
    }
}

/// Whether the manifest a running extension reports (`chrome.runtime.getManifest()`) is the
/// built one, so far as the extension reads it.
fn is_reported_manifest(built: &Value, reported: &Value) -> bool {
    let without_unread = |manifest: &Value| {
        let mut manifest = manifest.clone();
        if let Value::Object(keys) = &mut manifest {
            for key in DESCRIPTIVE_MANIFEST_KEYS.iter().chain(&REPORTED_ONLY_KEYS) {
                keys.remove(*key);
            }
        }
        manifest
    };
    is_same_value(&without_unread(built), &without_unread(reported))
}

impl PageRefresh {
    /// Whether a running extension that reports `manifest` was loaded from this build's manifest.
    pub fn is_loaded_with(&self, manifest: &Value) -> bool {
        is_reported_manifest(&self.manifest, manifest)
    }
}

/// Hashes the manifest without the keys a running extension never reads. `serde_json` keeps
/// object keys sorted, so equal manifests always hash alike.
pub(super) fn manifest_stamp(manifest: &Value) -> u64 {
    let mut manifest = manifest.clone();
    if let Value::Object(keys) = &mut manifest {
        for key in DESCRIPTIVE_MANIFEST_KEYS {
            keys.remove(key);
        }
    }
    hash_of(&manifest.to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::extension::refresh::manifest::is_reported_manifest;

    #[test]
    fn a_reported_manifest_matches_its_build_once_localized() {
        let built = json!({
            "name": "__MSG_name__",
            "version": "1.0.0",
            "content_scripts": [{ "matches": ["https://a.b/*"], "js": ["a.js"] }]
        });
        let reported = json!({
            "content_scripts": [{ "js": ["a.js"], "matches": ["https://a.b/*"] }],
            "current_locale": "en_US",
            "name": "Name",
            "version": "0.9.0"
        });
        assert!(is_reported_manifest(&built, &reported));
        let mut changed = reported;
        changed["content_scripts"][0]["js"] = json!(["b.js"]);
        assert!(!is_reported_manifest(&built, &changed));
    }
}
