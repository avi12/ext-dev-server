//! What the running browser is handed after a rebuild, read off the built manifest: the stylesheets
//! and the MAIN-world scripts for the page's own context, the other content scripts for the
//! extension's isolated one, and the background for its service worker. The debugging protocol
//! evaluates them with no `scripting` permission, and each new copy of a script retires the one
//! already running.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use crate::content_scripts::{is_pattern_match, ContentScriptEntry, FrameUrl, HostAccess, World};
use crate::error::Result;
use crate::pages::{read_pages, ExtensionPage};
use crate::swap::SwapSettings;

/// The manifest in a build output.
pub const MANIFEST_FILE: &str = "manifest.json";

const DEV_STYLE_ATTRIBUTE: &str = "data-ext-dev-style";
/// Tags the file name of a copy the dev server hands a page with the build it came from, so each
/// copy's code is told apart by its script URL.
pub const BUILD_QUERY: &str = "ext-dev-build";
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
    theme: Option<Value>,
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
    /// Its text, named after the copy for the debugger.
    pub source: String,
    /// The script URL this copy's code runs from: the file tagged with the build.
    pub copy: String,
}

impl Script {
    fn read(output_directory: &Path, file: &str) -> Result<Self> {
        Ok(Self {
            file: file.to_owned(),
            source: std::fs::read_to_string(output_directory.join(file))?,
            copy: String::new(),
        })
    }

    /// Names the copy after the build `tag`.
    fn tag(&mut self, tag: u64) {
        self.copy = format!("{}?{BUILD_QUERY}={tag:x}", self.file);
        self.source = format!("{}\n//# sourceURL={}", self.source, self.copy);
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
    /// Scripts the extension injects into the page's own context itself.
    pub injected_scripts: Vec<Script>,
    /// Scripts that run again in pages that already have this build, after a background swap.
    pub rerun_files: BTreeSet<String>,
    /// How the scripts are swapped.
    pub swap: Arc<SwapSettings>,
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
    /// Whether the build is a theme: no code, just the manifest's `theme` and its images.
    pub is_theme: bool,
    /// The extension's own HTML pages.
    pub pages: Vec<ExtensionPage>,
    /// The build output the files are read from.
    pub output_directory: PathBuf,
    /// How many of `entries` the manifest has; the content scripts the extension registered at
    /// runtime follow them.
    pub manifest_entry_count: usize,
    /// The build every copy is named after.
    pub build_tag: u64,
}

/// What one frame runs, by file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FrameScripts<'refresh> {
    /// The scripts of the extension's isolated world.
    pub isolated: Vec<&'refresh str>,
    /// The scripts of the page's own world.
    pub page: Vec<&'refresh str>,
    /// The stylesheets.
    pub style_sheets: Vec<&'refresh str>,
}

/// What an earlier refresh already read, reused when its entries are collected again.
#[derive(Default)]
struct Known {
    scripts: Vec<Script>,
    style_sheets: Vec<(String, String)>,
}

impl Known {
    fn take_script(&mut self, file: &str) -> Option<Script> {
        let i_script = self.scripts.iter().position(|script| script.file == file)?;
        Some(self.scripts.swap_remove(i_script))
    }

    fn take_style_sheet(&mut self, file: &str) -> Option<(String, String)> {
        let i_sheet = self
            .style_sheets
            .iter()
            .position(|(known, _)| known == file)?;
        Some(self.style_sheets.swap_remove(i_sheet))
    }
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
    /// Reads the manifest and the files it names from a build output, to be swapped as `swap`
    /// says.
    pub fn read(output_directory: &Path, swap: Arc<SwapSettings>) -> Result<Self> {
        let manifest_text = std::fs::read_to_string(output_directory.join(MANIFEST_FILE))?;
        let manifest: Manifest = serde_json::from_str(&manifest_text)?;
        let mut refresh = Self {
            manifest_stamp: manifest_stamp(&manifest_text)?,
            is_theme: manifest.theme.is_some(),
            ..Self::default()
        };
        for file in &swap.injected_scripts {
            refresh
                .injected_scripts
                .push(Script::read(output_directory, file)?);
        }
        refresh.swap = swap;

        refresh.output_directory = output_directory.to_path_buf();
        refresh.manifest_entry_count = manifest.content_scripts.len();
        refresh.entries = manifest.content_scripts;
        refresh.collect_entries(Known::default(), None)?;
        if let Some(file) = manifest.background.and_then(|entry| entry.service_worker) {
            refresh.background = Some(Script::read(output_directory, &file)?);
        }
        let action_icon = manifest.action.get("default_icon").unwrap_or(&Value::Null);
        refresh.icon_files = icon_paths(&manifest.icons)
            .chain(icon_paths(action_icon))
            .collect();
        refresh.manifest = serde_json::from_str(&manifest_text)?;
        refresh.tag_copies();
        refresh.pages = read_pages(output_directory)?;
        Ok(refresh)
    }

    /// Fills the patterns, scripts and stylesheets of every entry, each file once: what `known`
    /// holds of a file is reused, the rest is read from the build (and named after `tag`, once
    /// the copies are).
    fn collect_entries(&mut self, mut known: Known, tag: Option<u64>) -> Result<()> {
        self.matches.clear();
        self.page_scripts.clear();
        self.isolated_scripts.clear();
        self.style_sheets.clear();
        self.style_files.clear();
        let entries = std::mem::take(&mut self.entries);
        for entry in &entries {
            self.matches.extend(entry.matches.iter().cloned());
            for file in &entry.css {
                if !self.style_files.insert(file.clone()) {
                    continue;
                }
                let sheet = if let Some(sheet) = known.take_style_sheet(file) {
                    sheet
                } else {
                    let text = std::fs::read_to_string(self.output_directory.join(file))?;
                    (file.clone(), text)
                };
                self.style_sheets.push(sheet);
            }
            let scripts = match entry.world {
                World::Main => &mut self.page_scripts,
                World::Isolated => &mut self.isolated_scripts,
            };
            for file in &entry.scripts {
                if scripts.iter().any(|script| script.file == *file) {
                    continue;
                }
                let script = if let Some(script) = known.take_script(file) {
                    script
                } else {
                    let mut script = Script::read(&self.output_directory, file)?;
                    if let Some(tag) = tag {
                        script.tag(tag);
                    }
                    script
                };
                scripts.push(script);
            }
        }
        self.entries = entries;
        self.matches.sort();
        self.matches.dedup();
        self.style_expression = style_expression(&self.style_sheets.iter().collect::<Vec<_>>())?;
        Ok(())
    }

    /// The content scripts the extension registered at runtime, as last merged in.
    pub fn registered(&self) -> &[ContentScriptEntry] {
        self.entries
            .get(self.manifest_entry_count..)
            .unwrap_or_default()
    }

    /// The same refresh with the content scripts the extension registered at runtime in place of
    /// those merged in before, so every frame they run in is matched, swapped and started like a
    /// manifest script's. An entry naming files the build no longer has is left out.
    pub fn with_registered(&self, registered: Vec<ContentScriptEntry>) -> Result<Self> {
        let present: Vec<ContentScriptEntry> = registered
            .into_iter()
            .filter(|entry| {
                let is_built = entry
                    .scripts
                    .iter()
                    .chain(&entry.css)
                    .all(|file| self.output_directory.join(file).is_file());
                if !is_built {
                    tracing::debug!("a registered content script names files the build lacks");
                }
                is_built
            })
            .collect();
        if self.registered() == present.as_slice() {
            return Ok(self.clone());
        }
        let mut merged = self.clone();
        merged.entries.truncate(self.manifest_entry_count);
        merged.entries.extend(present);
        let known = Known {
            scripts: std::mem::take(&mut merged.page_scripts)
                .into_iter()
                .chain(std::mem::take(&mut merged.isolated_scripts))
                .collect(),
            style_sheets: std::mem::take(&mut merged.style_sheets),
        };
        merged.collect_entries(known, Some(self.build_tag))?;
        Ok(merged)
    }

    /// The scripts and stylesheets of the entries that take `frame`: within the host `access` the
    /// extension holds or, with none given, wherever each entry's own patterns reach.
    pub fn frame_scripts(
        &self,
        frame: FrameUrl<'_>,
        access: Option<&HostAccess>,
    ) -> FrameScripts<'_> {
        let mut scripts = FrameScripts::default();
        let entries = self.entries.iter().filter(|entry| match access {
            Some(access) => entry.is_for(frame, access),
            None => entry.is_on(frame),
        });
        for entry in entries {
            let files = entry.scripts.iter().map(String::as_str);
            match entry.world {
                World::Isolated => scripts.isolated.extend(files),
                World::Main => scripts.page.extend(files),
            }
            scripts
                .style_sheets
                .extend(entry.css.iter().map(String::as_str));
        }
        scripts
    }

    fn scripts_mut(&mut self) -> impl Iterator<Item = &mut Script> {
        self.page_scripts
            .iter_mut()
            .chain(&mut self.isolated_scripts)
            .chain(&mut self.injected_scripts)
            .chain(&mut self.background)
    }

    /// Names every copy after the build, which the same files always give the same tag.
    fn tag_copies(&mut self) {
        let texts: Vec<&str> = self
            .page_scripts
            .iter()
            .chain(&self.isolated_scripts)
            .chain(&self.injected_scripts)
            .chain(&self.background)
            .map(|script| script.source.as_str())
            .collect();
        let tag = hash_of(&(&self.style_sheets, texts));
        self.build_tag = tag;
        for script in self.scripts_mut() {
            script.tag(tag);
        }
    }

    /// Every content script, in the page's own context first, and those the extension injects.
    pub fn content_scripts(&self) -> impl Iterator<Item = &Script> {
        self.page_scripts
            .iter()
            .chain(&self.injected_scripts)
            .chain(&self.isolated_scripts)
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
        self.content_scripts()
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
            || self
                .page_scripts
                .iter()
                .chain(&self.injected_scripts)
                .any(|script| script.file == file);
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
        self.stamp_with(&self.isolated_scripts)
    }

    /// The stamp of this refresh handed with `isolated_scripts` as its isolated scripts.
    fn stamp_with(&self, isolated_scripts: &[Script]) -> u64 {
        hash_of(&(
            &self.style_expression,
            &self.page_scripts,
            isolated_scripts,
            &self.injected_scripts,
        ))
    }

    /// Marks a document as handed `without_isolated()` of this refresh, which is what a browser
    /// that starts every content script in the open tabs as it installs the extension (Firefox)
    /// did for it.
    pub fn installed_mark_expression(&self) -> String {
        let stamp = self.stamp_with(&[]);
        format!(r#"document.documentElement.setAttribute("{DEV_BUILD_ATTRIBUTE}", "{stamp}")"#)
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

    /// Whether a tab whose top frame is at `url` runs a script that is never swapped, so the tab is
    /// reloaded instead.
    pub fn is_reloaded_on(&self, url: &str) -> bool {
        let frame = FrameUrl {
            url,
            parent_url: None,
            is_top: true,
        };
        self.entries.iter().any(|entry| {
            let is_reloading = entry
                .scripts
                .iter()
                .any(|file| self.swap.is_reloaded_for(file));
            is_reloading && entry.is_on(frame)
        })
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
