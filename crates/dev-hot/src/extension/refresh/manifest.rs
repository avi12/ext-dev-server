//! Reading the built manifest: its entries, its icons, and the stamp of the keys a running
//! extension reads.

use serde::Deserialize;
use serde_json::Value;

use crate::error::Result;
use crate::extension::content_scripts::ContentScriptEntry;
use crate::extension::refresh::script::hash_of;

/// The manifest in a build output.
pub const MANIFEST_FILE: &str = "manifest.json";

/// Manifest keys a running extension never reads, so changing them takes no reload.
const DESCRIPTIVE_MANIFEST_KEYS: [&str; 6] = [
    "version",
    "version_name",
    "description",
    "homepage_url",
    "author",
    "developer",
];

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
    /// Firefox's background, in either manifest version.
    #[serde(default)]
    pub(super) scripts: Vec<String>,
    /// A background written as a page of its own.
    pub(super) page: Option<String>,
}

/// An icon entry is one path or a map of sizes to paths.
pub(super) fn icon_paths(entry: &Value) -> impl Iterator<Item = String> + '_ {
    let paths: Box<dyn Iterator<Item = &Value>> = match entry {
        Value::Object(sizes) => Box::new(sizes.values()),
        single => Box::new(std::iter::once(single)),
    };
    paths.filter_map(Value::as_str).map(str::to_owned)
}

/// Hashes the manifest without the keys a running extension never reads. `serde_json` keeps
/// object keys sorted, so equal manifests always hash alike.
pub(super) fn manifest_stamp(text: &str) -> Result<u64> {
    let mut manifest: Value = serde_json::from_str(text)?;
    if let Value::Object(keys) = &mut manifest {
        for key in DESCRIPTIVE_MANIFEST_KEYS {
            keys.remove(key);
        }
    }
    Ok(hash_of(&manifest.to_string()))
}
