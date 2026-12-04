//! The backgrounds that are more than one classic script. A module service worker imports other
//! modules, and a service worker allows no `import()`, so a swap evaluates the whole graph bundled
//! into one classic script. A classic one that calls `importScripts` is handed the browser's stored
//! copies by it, so a swap evaluates the rebuilt files ahead of the worker's own. A build without a service worker (Firefox: `background.scripts` or a
//! `background.page` in both manifest versions) runs in a document no debugger swaps into, so the
//! driver starts it again instead.

use std::collections::BTreeSet;
use std::path::Path;

use tokio::process::Command;

use crate::error::{Error, Result};
use crate::extension::pages::{imported_scripts, walk_scripts};
use crate::extension::refresh::manifest::{BackgroundEntry, BackgroundKind};
use crate::extension::refresh::{PageRefresh, Script};

const BUN: &str = "bun";
/// Has `importScripts` skip the files a swap already ran, whose names go in place of `__RAN__`.
const SKIP_RAN_IMPORTS: &str = "(() => { const ran = __RAN__; const load = self.__devImportScripts ??= self.importScripts.bind(self); self.importScripts = (...urls) => { for (const url of urls) if (!ran.includes(new URL(url, self.location.href).pathname.slice(1))) load(url); }; })();";
const ROOT_VARIABLE: &str = "EXT_DEV_BUNDLE_ROOT";
const ENTRY_VARIABLE: &str = "EXT_DEV_BUNDLE_ENTRY";
/// Set when the bundle is to leave the entry's exports in `globalThis.__extDevLoaded`.
const EXPORTS_VARIABLE: &str = "EXT_DEV_BUNDLE_EXPORTS";
/// Writes the built module graph of one entry to stdout as a classic script. Built imports may
/// start at the extension's root, and `import.meta.url` stays each module's own address.
const BUNDLE_PROGRAM: &str = r#"
const { join, relative } = require("node:path");
const root = process.env.EXT_DEV_BUNDLE_ROOT;
const inBuild = {
  name: "in-build",
  setup(build) {
    build.onResolve({ filter: /^\// }, args => args.importer ? { path: join(root, args.path) } : undefined);
    build.onLoad({ filter: /\.m?js$/ }, async args => {
      const file = relative(root, args.path).replaceAll("\\", "/");
      const url = `new URL(${JSON.stringify("/" + file)}, self.location.href).href`;
      const text = await Bun.file(args.path).text();
      return { contents: text.replace(/\bimport\.meta\.url\b/g, () => url), loader: "js" };
    });
  }
};
const entry = join(root, process.env.EXT_DEV_BUNDLE_ENTRY);
const exporting = {
  name: "exporting",
  setup(build) {
    build.onResolve({ filter: /^ext-dev-exports$/ }, () => ({ path: "entry", namespace: "ext-dev" }));
    build.onLoad({ filter: /^entry$/, namespace: "ext-dev" }, () => ({
      contents: `import * as exported from ${JSON.stringify(entry.replaceAll("\\", "/"))}; globalThis.__extDevLoaded = exported;`,
      loader: "js"
    }));
  }
};
const isExporting = process.env.EXT_DEV_BUNDLE_EXPORTS !== undefined;
const built = await Bun.build({
  entrypoints: [isExporting ? "ext-dev-exports" : entry],
  format: "iife",
  target: "browser",
  plugins: [exporting, inBuild]
});
process.stdout.write(await built.outputs[0].text());
"#;

/// The module graph of `entry` in the build at `root` as one classic script; with `is_exporting`,
/// one that leaves the entry's exports in `globalThis.__extDevLoaded`.
async fn bundle(root: &Path, entry: &str, is_exporting: bool) -> Result<String> {
    let root = std::path::absolute(root)?;
    let mut command = Command::new(BUN);
    command
        .args(["--no-env-file", "-e", BUNDLE_PROGRAM])
        .env(ROOT_VARIABLE, &root)
        .env(ENTRY_VARIABLE, entry)
        .current_dir(&root)
        .kill_on_drop(true);
    if is_exporting {
        command.env(EXPORTS_VARIABLE, "1");
    }
    let output = command.output().await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Host {
            message: format!("bundling {entry}: {}", stderr.trim()),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The module at `entry` as a classic script that leaves its exports to be picked up.
pub(super) async fn bundle_exports(root: &Path, entry: &str) -> Result<String> {
    bundle(root, entry, true).await
}

impl PageRefresh {
    /// Reads what a service worker loads besides its own script (a module worker's imports, a
    /// classic one's `importScripts`), so a change to any of it swaps the worker.
    pub(super) fn read_modules(&mut self, entry: &BackgroundEntry) -> Result<()> {
        let Some(worker) = entry.service_worker.as_deref() else {
            return Ok(());
        };
        self.is_module_background = entry.kind == BackgroundKind::Module;
        let worker = in_build(worker);
        if !self.is_module_background {
            let mut seen = BTreeSet::from([worker.clone()]);
            return self.read_imported_scripts(&worker, &mut seen);
        }
        let mut files = BTreeSet::new();
        let started = vec![worker.clone()];
        walk_scripts(&self.output_directory, started, &mut files, |_| {});
        files.remove(&worker);
        // A specifier that only looks like an import names no file
        files.retain(|file| self.output_directory.join(file).is_file());
        for file in files {
            self.background_modules
                .push(Script::read(&self.output_directory, &file)?);
        }
        Ok(())
    }

    /// The files `file` imports with `importScripts`, and theirs, each before the file that
    /// imports it.
    fn read_imported_scripts(&mut self, file: &str, seen: &mut BTreeSet<String>) -> Result<()> {
        let source = std::fs::read_to_string(self.output_directory.join(file))?;
        for imported in imported_scripts(file, &source) {
            let is_built = self.output_directory.join(&imported).is_file();
            let is_new = seen.insert(imported.clone());
            let is_skipped = !is_built || !is_new;
            if is_skipped {
                continue;
            }
            self.read_imported_scripts(&imported, seen)?;
            self.background_modules
                .push(Script::read(&self.output_directory, &imported)?);
        }
        Ok(())
    }

    /// A classic worker's script behind everything it imports, as one script.
    fn with_imports(&self, background: &Script) -> Result<Script> {
        let ran: Vec<&str> = self
            .background_modules
            .iter()
            .map(|script| script.file.as_str())
            .collect();
        let skip = SKIP_RAN_IMPORTS.replace("__RAN__", &serde_json::to_string(&ran)?);
        let imported = self.background_modules.iter().map(|script| &*script.source);
        let parts: Vec<&str> = std::iter::once(skip.as_str())
            .chain(imported)
            .chain([&*background.source])
            .collect();
        Ok(Script {
            source: parts.join("\n;").into(),
            ..background.clone()
        })
    }

    /// What a swap evaluates in the running service worker: its script as built, behind what it
    /// imports with `importScripts`, or a module worker's whole graph bundled into one classic
    /// script.
    pub async fn background_for_swap(&self) -> Result<Option<Script>> {
        let Some(background) = &self.background else {
            return Ok(None);
        };
        if !self.is_module_background {
            if self.background_modules.is_empty() {
                return Ok(Some(background.clone()));
            }
            return self.with_imports(background).map(Some);
        }
        let source = bundle(&self.output_directory, &background.file, false).await?;
        let mut bundled = Script {
            source: source.into(),
            ..background.clone()
        };
        bundled.tag(self.build_tag);
        Ok(Some(bundled))
    }

    /// Notes every file the background document runs, so a change to one restarts it,
    /// and takes that document out of the pages an update reaches. A chunk a page shares with it
    /// counts as the background's.
    pub(super) fn read_background_document(&mut self, entry: &BackgroundEntry) {
        let mut files = BTreeSet::new();
        let scripts = entry.scripts.iter().map(|file| in_build(file));
        walk_scripts(
            &self.output_directory,
            scripts.collect(),
            &mut files,
            |_| {},
        );
        if let Some(page) = entry.page.as_deref().map(in_build) {
            if let Some(index) = self.pages.iter().position(|known| known.file == page) {
                files.extend(self.pages.remove(index).files);
            }
        }
        self.background_files = files;
    }
}

/// A manifest path as the build's files are named, without its leading slash.
fn in_build(file: &str) -> String {
    file.trim_start_matches('/').to_owned()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use crate::continuity::swap::SwapSettings;
    use crate::error::Result;
    use crate::extension::refresh::{PageRefresh, MANIFEST_FILE};

    #[tokio::test]
    async fn a_module_background_swaps_with_every_module_it_imports() -> Result<()> {
        let root = std::env::temp_dir().join(format!("dev-module-{}", std::process::id()));
        std::fs::create_dir_all(root.join("chunks"))?;
        let manifest = json!({ "background": { "service_worker": "worker.js", "type": "module" } });
        std::fs::write(root.join(MANIFEST_FILE), manifest.to_string())?;
        let worker = r#"import { name } from "/chunks/name.js"; globalThis.hello = name;"#;
        std::fs::write(root.join("worker.js"), worker)?;
        let module = "export const name = import.meta.url;";
        std::fs::write(root.join("chunks/name.js"), module)?;
        let refresh = PageRefresh::read(&root, Arc::new(SwapSettings::default()))?;
        assert!(refresh.is_swappable("chunks/name.js", true, refresh.manifest_stamp));
        let bundle = refresh
            .background_for_swap()
            .await?
            .map(|script| script.source);
        let bundle = bundle.unwrap_or_default();
        assert!(!bundle.contains("import {"), "{bundle}");
        assert!(bundle.contains(r#"new URL("/chunks/name.js", self.location.href)"#));
        assert!(bundle.contains("//# sourceURL=worker.js?ext-dev-build="));
        Ok(())
    }
}
