//! What the running browser is handed after a rebuild, read off the built manifest: the stylesheets
//! and the MAIN-world scripts for the page's own context, the other content scripts for the
//! extension's isolated one, and the background for its service worker. The debugging protocol
//! evaluates them with no `scripting` permission, and each new copy of a script retires the one
//! already running.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::content_scripts::{is_pattern_match, ContentScriptEntry, World};
use crate::error::Result;
use crate::pages::{read_pages, ExtensionPage};

/// The manifest in a build output.
pub const MANIFEST_FILE: &str = "manifest.json";

const DEV_STYLE_ATTRIBUTE: &str = "data-ext-dev-style";
/// On `<html>`, so every world of a document reads the one mark.
const DEV_BUILD_ATTRIBUTE: &str = "data-ext-dev-build";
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
struct Manifest {
    #[serde(default)]
    content_scripts: Vec<ContentScriptEntry>,
    background: Option<BackgroundEntry>,
    #[serde(default)]
    icons: Value,
    #[serde(default)]
    action: Value,
}

#[derive(Deserialize)]
struct BackgroundEntry {
    /// Chromium's alone: Firefox's background page links the open tabs again on a reload.
    service_worker: Option<String>,
}

/// One built script and the source it is evaluated as.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Script {
    /// The output file, as the manifest names it.
    pub file: String,
    /// Its text, named after the file for the debugger.
    pub source: String,
}

impl Script {
    fn read(output_directory: &Path, file: &str) -> Result<Self> {
        let text = std::fs::read_to_string(output_directory.join(file))?;
        Ok(Self {
            file: file.to_owned(),
            source: format!("{text}\n//# sourceURL={file}"),
        })
    }
}

/// What the running browser is handed, and the files it came from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageRefresh {
    /// The manifest's match patterns.
    pub matches: Vec<String>,
    /// Puts every stylesheet in place, in the page's own context.
    pub style_expression: String,
    /// The output files the stylesheets came from.
    pub style_files: BTreeSet<String>,
    /// Evaluated in order, in the page's own context.
    pub page_scripts: Vec<Script>,
    /// Evaluated in order, in the extension's isolated context.
    pub isolated_scripts: Vec<Script>,
    /// The service worker, when the build has one.
    pub background: Option<Script>,
    /// The toolbar and extension icons.
    pub icon_files: BTreeSet<String>,
    /// Identifies the manifest's keys a running extension reads.
    pub manifest_stamp: u64,
    /// The manifest's content script entries, which decide which frame runs which script.
    pub entries: Vec<ContentScriptEntry>,
    /// Each stylesheet's file and text.
    pub style_sheets: Vec<(String, String)>,
    /// The manifest as the extension reads it.
    pub manifest: Value,
    /// The extension's own HTML pages.
    pub pages: Vec<ExtensionPage>,
}

fn hash_of(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// The extension's own stylesheets stay as loaded, so each rebuilt one comes as a `<style>` tagged
/// with its file and replaced in place on the next rebuild.
fn style_expression(style_sheets: &[&(String, String)]) -> Result<String> {
    let sheets = serde_json::to_string(style_sheets)?;
    Ok(format!(
        r#"(() => {{
  for (const [file, text] of {sheets}) {{
    const selector = 'style[{DEV_STYLE_ATTRIBUTE}="' + CSS.escape(file) + '"]';
    const elStyle = document.querySelector(selector) ?? document.documentElement.appendChild(document.createElement("style"));
    elStyle.setAttribute("{DEV_STYLE_ATTRIBUTE}", file);
    elStyle.textContent = text;
  }}
}})()"#
    ))
}

/// An icon entry is one path or a map of sizes to paths.
fn icon_paths(entry: &Value) -> impl Iterator<Item = String> + '_ {
    let paths: Box<dyn Iterator<Item = &Value>> = match entry {
        Value::Object(sizes) => Box::new(sizes.values()),
        single => Box::new(std::iter::once(single)),
    };
    paths.filter_map(Value::as_str).map(str::to_owned)
}

/// Hashes the manifest without the keys a running extension never reads. `serde_json` keeps
/// object keys sorted, so equal manifests always hash alike.
fn manifest_stamp(text: &str) -> Result<u64> {
    let mut manifest: Value = serde_json::from_str(text)?;
    if let Value::Object(keys) = &mut manifest {
        for key in DESCRIPTIVE_MANIFEST_KEYS {
            keys.remove(key);
        }
    }
    Ok(hash_of(&manifest.to_string()))
}

impl PageRefresh {
    /// Reads the manifest and the files it names from a build output.
    pub fn read(output_directory: &Path) -> Result<Self> {
        let manifest_text = std::fs::read_to_string(output_directory.join(MANIFEST_FILE))?;
        let manifest: Manifest = serde_json::from_str(&manifest_text)?;
        let mut refresh = Self {
            manifest_stamp: manifest_stamp(&manifest_text)?,
            ..Self::default()
        };

        for content_script in &manifest.content_scripts {
            refresh
                .matches
                .extend(content_script.matches.iter().cloned());
            for file in &content_script.css {
                let text = std::fs::read_to_string(output_directory.join(file))?;
                refresh.style_sheets.push((file.clone(), text));
                refresh.style_files.insert(file.clone());
            }
            let scripts = match content_script.world {
                World::Main => &mut refresh.page_scripts,
                World::Isolated => &mut refresh.isolated_scripts,
            };
            for file in &content_script.scripts {
                scripts.push(Script::read(output_directory, file)?);
            }
        }
        if let Some(file) = manifest.background.and_then(|entry| entry.service_worker) {
            refresh.background = Some(Script::read(output_directory, &file)?);
        }
        let action_icon = manifest.action.get("default_icon").unwrap_or(&Value::Null);
        refresh.icon_files = icon_paths(&manifest.icons)
            .chain(icon_paths(action_icon))
            .collect();
        refresh.matches.sort();
        refresh.matches.dedup();
        refresh.style_expression =
            style_expression(&refresh.style_sheets.iter().collect::<Vec<_>>())?;
        refresh.manifest = serde_json::from_str(&manifest_text)?;
        refresh.entries = manifest.content_scripts;
        refresh.pages = read_pages(output_directory)?;
        Ok(refresh)
    }

    /// Puts the stylesheets of `files` in place.
    pub fn style_expression_for(&self, files: &[&str]) -> Result<String> {
        let chosen: Vec<_> = self
            .style_sheets
            .iter()
            .filter(|(file, _)| files.contains(&file.as_str()))
            .collect();
        style_expression(&chosen)
    }

    /// The source of the content script or background built as `file`.
    pub fn script_source(&self, file: &str) -> Option<&str> {
        self.page_scripts
            .iter()
            .chain(&self.isolated_scripts)
            .chain(&self.background)
            .find(|script| script.file == file)
            .map(|script| script.source.as_str())
    }

    /// Whether `file` is the background's.
    pub fn is_background(&self, file: &str) -> bool {
        self.background
            .as_ref()
            .is_some_and(|background| background.file == file)
    }

    /// Whether a new copy of `file` can be put in place in the running browser, with the
    /// extension's own contexts in reach or not, and the loaded manifest's stamp.
    pub fn is_swappable(
        &self,
        file: &str,
        is_extension_reachable: bool,
        loaded_stamp: u64,
    ) -> bool {
        let is_page_file = self.style_files.contains(file)
            || self.page_scripts.iter().any(|script| script.file == file);
        let is_extension_file = self.is_background(file)
            || self.icon_files.contains(file)
            || self
                .isolated_scripts
                .iter()
                .any(|script| script.file == file);
        let is_descriptive_manifest_change =
            file == MANIFEST_FILE && self.manifest_stamp == loaded_stamp;
        is_page_file
            || self.is_extension_page_file(file)
            || is_descriptive_manifest_change
            || (is_extension_reachable && is_extension_file)
    }

    /// Whether `file` is one of the extension's own pages or something one loads: the open pages
    /// take it in place, each the way the project asks.
    pub fn is_extension_page_file(&self, file: &str) -> bool {
        self.pages.iter().any(|page| page.files.contains(file))
    }

    /// The same refresh for pages whose isolated context is out of reach.
    #[must_use]
    pub fn without_isolated(self) -> Self {
        Self {
            isolated_scripts: Vec::new(),
            ..self
        }
    }

    /// Identifies what a document was handed.
    fn stamp(&self) -> u64 {
        hash_of(&(
            &self.style_expression,
            &self.page_scripts,
            &self.isolated_scripts,
        ))
    }

    /// True in a document that has run its own content scripts and was not handed this refresh: one
    /// swapped earlier would otherwise be retired by the older script still to start.
    pub fn is_stale_expression(&self) -> String {
        let stamp = self.stamp();
        format!(
            r#"document.readyState !== "loading" && document.documentElement.getAttribute("{DEV_BUILD_ATTRIBUTE}") !== "{stamp}""#
        )
    }

    /// Marks a document as handed this refresh.
    pub fn mark_expression(&self) -> String {
        let stamp = self.stamp();
        format!(r#"document.documentElement.setAttribute("{DEV_BUILD_ATTRIBUTE}", "{stamp}")"#)
    }

    /// Whether the content scripts run on `url`.
    pub fn is_matching(&self, url: &str) -> bool {
        self.matches
            .iter()
            .any(|pattern| is_pattern_match(pattern, url))
    }
}

#[cfg(test)]
mod tests;
