//! Which files of a build the browser reads from disk each time one is asked for, as opposed to
//! those it takes in as it loads the extension: what the manifest names and what a running context
//! holds.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::extension::refresh::locales::is_locale_file;
use crate::extension::refresh::MANIFEST_FILE;

/// The one manifest key naming files the browser only serves.
const SERVED_ONLY_KEY: &str = "web_accessible_resources";

/// Every string of the manifest, as the path in the build it would name.
fn named_files(value: &Value, named: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            let path = text.trim_start_matches("./").trim_start_matches('/');
            named.insert(path.to_owned());
        }
        Value::Array(items) => {
            for item in items {
                named_files(item, named);
            }
        }
        Value::Object(keys) => {
            for (_key, entry) in keys.iter().filter(|(key, _)| *key != SERVED_ONLY_KEY) {
                named_files(entry, named);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// The files the browser takes in once: those `manifest` names and the `held` scripts (paths in
/// the build), which a running context keeps.
pub(super) fn loaded_files<'script>(
    manifest: &Value,
    held: impl Iterator<Item = &'script str>,
) -> BTreeSet<String> {
    let mut loaded = BTreeSet::new();
    named_files(manifest, &mut loaded);
    loaded.extend(held.map(str::to_owned));
    loaded
}

/// Whether the next request for `file` reads the new copy off disk, so nothing has to be reloaded
/// for it: anything that is not among `loaded`, scripts nothing holds included.
pub(super) fn is_asset(file: &str, loaded: &BTreeSet<String>) -> bool {
    let is_read_at_load = file == MANIFEST_FILE || is_locale_file(file);
    !is_read_at_load && !loaded.contains(file)
}
