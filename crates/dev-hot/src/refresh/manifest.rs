//! Reading the built manifest: its entries, its icons, and the stamp of the keys a running
//! extension reads.

use serde::Deserialize;
use serde_json::Value;

use crate::content_scripts::ContentScriptEntry;
use crate::error::Result;
use crate::refresh::script::hash_of;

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
    #[serde(default)]
    pub(super) action: Value,
    pub(super) theme: Option<Value>,
}

#[derive(Deserialize)]
pub(super) struct BackgroundEntry {
    /// Chromium's alone: Firefox's background page links the open tabs again on a reload.
    pub(super) service_worker: Option<String>,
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
