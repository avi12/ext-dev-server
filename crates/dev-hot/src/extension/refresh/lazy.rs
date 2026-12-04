//! The modules content scripts `import()` at runtime. A document keeps the module it first read
//! from an address for as long as it lives, so a rebuilt one can't be imported again there: each
//! swapped content script carries its modules, bundled, and has its `import()` calls answer with
//! them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use crate::error::Result;
use crate::extension::pages::walk_scripts;
use crate::extension::refresh::background::bundle_exports;
use crate::extension::refresh::PageRefresh;

const IMPORT_CALL: &str = "import(";
/// What an `import(` is rewritten to: the call itself is handed to the helper, which makes it for
/// any address the script carries no module for.
const CARRIED_IMPORT_CALL: &str = "__extDevImport((url) => import(url), ";
/// Defines the helper, on one line so the script's own lines keep their numbers.
const IMPORT_HELPER: &str = r#"globalThis.__extDevImport ??= (load, url) => Promise.resolve().then(() => { const at = new URL(url, location.href); const carried = at.protocol.endsWith("extension:") ? globalThis.__extDevModules?.get(at.pathname.slice(1)) : undefined; return carried ? carried() : load(url); });"#;
const SCRIPT_EXTENSIONS: [&str; 2] = ["js", "mjs"];
const QUOTES: [char; 3] = ['"', '\'', '`'];

/// The modules one content script imports at runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LazyImports {
    /// The files it names, as paths in the build.
    pub entries: Vec<String>,
    /// Those and everything they import.
    pub files: BTreeSet<String>,
}

/// The build's script files, as paths in it.
fn built_scripts(root: &Path, directory: &Path, found: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            built_scripts(root, &path, found);
            continue;
        }
        let is_script = path
            .extension()
            .is_some_and(|extension| SCRIPT_EXTENSIONS.iter().any(|known| extension == *known));
        let relative = path.strip_prefix(root).ok().and_then(Path::to_str);
        if let Some(relative) = relative.filter(|_| is_script) {
            found.push(relative.replace('\\', "/"));
        }
    }
}

/// Whether `source` holds `file` as a string, from the extension's root.
fn is_named(source: &str, file: &str) -> bool {
    source.match_indices(file).any(|(start, _)| {
        let before = source.get(..start).unwrap_or_default();
        let before = before.strip_suffix('/').unwrap_or(before);
        let after = source.get(start + file.len()..).unwrap_or_default();
        before.ends_with(QUOTES) && after.starts_with(QUOTES)
    })
}

/// `source` with every `import()` call answered by the helper; nothing when it makes none.
fn carried_calls(source: &str) -> Option<String> {
    let mut rewritten = String::with_capacity(source.len());
    let mut copied = 0;
    for (start, call) in source.match_indices(IMPORT_CALL) {
        let before = source.get(..start).unwrap_or_default();
        // A longer name, a method or text that only ends like the keyword
        let is_part_of_another = before.ends_with(|previous: char| {
            previous.is_alphanumeric() || "_$.".contains(previous) || QUOTES.contains(&previous)
        });
        if is_part_of_another {
            continue;
        }
        rewritten.push_str(source.get(copied..start).unwrap_or_default());
        rewritten.push_str(CARRIED_IMPORT_CALL);
        copied = start + call.len();
    }
    let is_unchanged = copied == 0;
    if is_unchanged {
        return None;
    }
    rewritten.push_str(source.get(copied..).unwrap_or_default());
    Some(rewritten)
}

impl PageRefresh {
    /// Notes which modules each content script that calls `import()` names.
    pub(super) fn read_lazy_imports(&mut self) {
        let importing: Vec<(&str, &str)> = self
            .content_scripts()
            .filter(|script| script.source.contains(IMPORT_CALL))
            .map(|script| (script.file.as_str(), &*script.source))
            .collect();
        if importing.is_empty() {
            return;
        }
        let mut built = Vec::new();
        built_scripts(&self.output_directory, &self.output_directory, &mut built);
        built.sort();
        let mut lazy = BTreeMap::new();
        for (script, source) in importing {
            let entries: Vec<String> = built
                .iter()
                .filter(|file| file.as_str() != script && is_named(source, file))
                .cloned()
                .collect();
            if entries.is_empty() {
                continue;
            }
            let mut files = BTreeSet::new();
            walk_scripts(&self.output_directory, entries.clone(), &mut files, |_| {});
            lazy.insert(script.to_owned(), LazyImports { entries, files });
        }
        self.lazy_imports = lazy;
    }

    /// Every file a content script imports at runtime, directly or through another.
    pub fn lazy_files(&self) -> impl Iterator<Item = &str> {
        self.lazy_imports
            .values()
            .flat_map(|imports| imports.files.iter().map(String::as_str))
    }

    /// Has each content script that imports modules at runtime carry them as built, so a swapped
    /// copy imports the rebuilt ones even where the document already read the old ones.
    pub async fn carry_lazy_imports(&mut self) -> Result<()> {
        let mut bundles: BTreeMap<&str, String> = BTreeMap::new();
        let entries: BTreeSet<&str> = self
            .lazy_imports
            .values()
            .flat_map(|imports| imports.entries.iter().map(String::as_str))
            .collect();
        for entry in entries {
            bundles.insert(entry, bundle_exports(&self.output_directory, entry).await?);
        }
        let mut carried = BTreeMap::new();
        for (script, imports) in &self.lazy_imports {
            let mut modules = String::new();
            for entry in &imports.entries {
                let Some(bundle) = bundles.get(entry.as_str()) else {
                    continue;
                };
                let name = serde_json::to_string(entry)?;
                // Writing to a string can't fail
                write!(
                    modules,
                    "\n;(globalThis.__extDevModules ??= new Map()).set({name}, (() => {{ let loaded; return () => {{ if (!loaded) {{\n{bundle}\nloaded = globalThis.__extDevLoaded; }} return loaded; }}; }})());"
                )
                .ok();
            }
            carried.insert(script.clone(), modules);
        }
        self.rewrite_content_scripts(|file, source| {
            let modules = carried.get(file)?;
            let rewritten = carried_calls(source)?;
            Some((IMPORT_HELPER, rewritten + modules))
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use crate::continuity::swap::SwapSettings;
    use crate::error::Result;
    use crate::extension::refresh::lazy::{carried_calls, is_named};
    use crate::extension::refresh::{PageRefresh, MANIFEST_FILE};

    #[test]
    fn only_the_keyword_is_rewritten() {
        let rewritten = carried_calls("a.import(1);reimport(2);await import(url)");
        let rewritten = rewritten.unwrap_or_default();
        assert!(rewritten.starts_with("a.import(1);reimport(2);await __extDevImport("));
        assert!(carried_calls("a.import(1)").is_none());
        assert!(is_named(r#"getURL("/chunks/a.js")"#, "chunks/a.js"));
        assert!(!is_named(r#"getURL("other/chunks/a.js")"#, "chunks/a.js"));
    }

    #[tokio::test]
    async fn a_content_script_carries_what_it_imports() -> Result<()> {
        let root = std::env::temp_dir().join(format!("dev-lazy-{}", std::process::id()));
        std::fs::create_dir_all(root.join("chunks"))?;
        let manifest = json!({ "content_scripts": [{ "matches": ["*://*/*"], "js": ["c.js"] }] });
        std::fs::write(root.join(MANIFEST_FILE), manifest.to_string())?;
        std::fs::write(
            root.join("c.js"),
            r#"import(chrome.runtime.getURL("chunks/a.js"));"#,
        )?;
        let module = r#"import { b } from "./b.js"; export const a = b;"#;
        std::fs::write(root.join("chunks/a.js"), module)?;
        std::fs::write(root.join("chunks/b.js"), r#"export const b = "rebuilt";"#)?;
        let mut refresh = PageRefresh::read(&root, Arc::new(SwapSettings::default()))?;
        for file in ["chunks/a.js", "chunks/b.js"] {
            assert!(
                refresh.is_swappable(file, true, refresh.manifest_stamp),
                "{file}"
            );
            assert!(!refresh.is_asset(file), "{file}");
        }
        refresh.carry_lazy_imports().await?;
        std::fs::remove_dir_all(&root)?;
        let source = refresh.script_source("c.js").unwrap_or_default();
        assert!(source.contains(r#"set("chunks/a.js""#), "{source}");
        assert!(source.contains("\"rebuilt\""), "{source}");
        Ok(())
    }
}
