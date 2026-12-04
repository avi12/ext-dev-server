//! The backgrounds that are more than one classic script. A module service worker imports other
//! modules, and a service worker allows no `import()`, so a swap evaluates the whole graph bundled
//! into one classic script. A build without a service worker (Firefox: `background.scripts` or a
//! `background.page` in both manifest versions) runs in a document no debugger swaps into, so the
//! driver starts it again instead.

use std::collections::BTreeSet;

use tokio::process::Command;

use crate::error::{Error, Result};
use crate::extension::pages::walk_scripts;
use crate::extension::refresh::manifest::{BackgroundEntry, BackgroundKind};
use crate::extension::refresh::{PageRefresh, Script};

const BUN: &str = "bun";
const ROOT_VARIABLE: &str = "EXT_DEV_BUNDLE_ROOT";
const ENTRY_VARIABLE: &str = "EXT_DEV_BUNDLE_ENTRY";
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
const built = await Bun.build({
  entrypoints: [join(root, process.env.EXT_DEV_BUNDLE_ENTRY)],
  format: "iife",
  target: "browser",
  plugins: [inBuild]
});
process.stdout.write(await built.outputs[0].text());
"#;

impl PageRefresh {
    /// Reads the modules a module service worker imports, so a change to any of them swaps it.
    pub(super) fn read_modules(&mut self, entry: &BackgroundEntry) -> Result<()> {
        let is_module = entry.kind == BackgroundKind::Module;
        let Some(worker) = entry.service_worker.as_deref().filter(|_| is_module) else {
            return Ok(());
        };
        self.is_module_background = true;
        let worker = in_build(worker);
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

    /// What a swap evaluates in the running service worker: its script as built, or a module
    /// worker's whole graph bundled into one classic script.
    pub async fn background_for_swap(&self) -> Result<Option<Script>> {
        let Some(background) = &self.background else {
            return Ok(None);
        };
        if !self.is_module_background {
            return Ok(Some(background.clone()));
        }
        let output = Command::new(BUN)
            .args(["--no-env-file", "-e", BUNDLE_PROGRAM])
            .env(ROOT_VARIABLE, std::path::absolute(&self.output_directory)?)
            .env(ENTRY_VARIABLE, &background.file)
            .current_dir(&self.output_directory)
            .kill_on_drop(true)
            .output()
            .await?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Host {
                message: format!("bundling the module background: {}", stderr.trim()),
            });
        }
        let mut bundle = Script {
            source: String::from_utf8_lossy(&output.stdout).into(),
            ..background.clone()
        };
        bundle.tag(self.build_tag);
        Ok(Some(bundle))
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
