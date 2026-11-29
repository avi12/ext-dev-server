//! Which files of a build the browser reads from disk each time one is asked for, as opposed to
//! those it takes in as it loads the extension: what the manifest names and what a script imports.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

use crate::pages::imported_files;
use crate::refresh::MANIFEST_FILE;

/// The folder of the messages, which the browser reads as it loads the extension.
const LOCALES_DIRECTORY: &str = "_locales/";
/// The one manifest key naming files the browser only serves.
const SERVED_ONLY_KEY: &str = "web_accessible_resources";
/// Code is swapped or reloaded for, never merely served.
const SCRIPT_EXTENSIONS: [&str; 3] = [".js", ".mjs", ".cjs"];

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

/// The files the browser or a script takes in once: those `manifest` names and those the
/// `scripts` (paths in the build), or what they import, import.
pub(super) fn loaded_files<'script>(
    output_directory: &Path,
    manifest: &Value,
    scripts: impl Iterator<Item = &'script str>,
) -> BTreeSet<String> {
    let mut loaded = BTreeSet::new();
    named_files(manifest, &mut loaded);
    let mut pending: Vec<String> = scripts.map(str::to_owned).collect();
    let mut followed = BTreeSet::new();
    while let Some(script) = pending.pop() {
        if !followed.insert(script.clone()) {
            continue;
        }
        let source = std::fs::read_to_string(output_directory.join(&script)).unwrap_or_default();
        for imported in imported_files(&script, &source) {
            loaded.insert(imported.clone());
            pending.push(imported);
        }
    }
    loaded
}

/// Whether the next request for `file` reads the new copy off disk, so nothing has to be swapped
/// or reloaded for it: an image, font, data file or wasm module that is not among `loaded`.
pub(super) fn is_asset(file: &str, loaded: &BTreeSet<String>) -> bool {
    let is_script = SCRIPT_EXTENSIONS
        .iter()
        .any(|extension| file.ends_with(extension));
    let is_read_at_load = file == MANIFEST_FILE || file.starts_with(LOCALES_DIRECTORY);
    !is_script && !is_read_at_load && !loaded.contains(file)
}
