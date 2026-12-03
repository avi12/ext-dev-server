//! What the running browser is handed after a rebuild, read off the built manifest: the stylesheets
//! and the MAIN-world scripts for the page's own context, the other content scripts for the
//! extension's isolated one, and the background for its service worker. The debugging protocol
//! evaluates them with no `scripting` permission, and each new copy of a script retires the one
//! already running.

mod assets;
mod background;
mod locales;
mod manifest;
mod marks;
mod script;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use crate::continuity::swap::SwapSettings;
use crate::error::Result;
use crate::extension::content_scripts::{
    is_pattern_match, ContentScriptEntry, FrameUrl, HostAccess, World,
};
use crate::extension::pages::{read_pages, ExtensionPage};

use locales::read_locales;
pub use locales::I18N_FACTORY;
pub use manifest::MANIFEST_FILE;
use manifest::{icon_paths, manifest_stamp, Manifest};
use marks::style_expression;
pub use marks::Stamps;
use script::Known;
pub use script::{is_same_source, Script, BUILD_QUERY};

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
    /// The never-swapped scripts whose tabs are reloaded once the extension has been.
    pub reload_files: BTreeSet<String>,
    /// How the scripts are swapped.
    pub swap: Arc<SwapSettings>,
    /// The service worker, when the build has one.
    pub background: Option<Script>,
    /// What a background without a service worker runs, by file.
    pub background_files: BTreeSet<String>,
    /// The toolbar and extension icons.
    pub icon_files: BTreeSet<String>,
    /// What the manifest names and the scripts import, which the browser takes in as it loads
    /// them rather than on each request.
    pub loaded_files: BTreeSet<String>,
    /// Identifies the manifest's keys a running extension reads.
    pub manifest_stamp: u64,
    /// The manifest's content script entries, which decide which frame runs which script.
    pub entries: Vec<ContentScriptEntry>,
    /// Each stylesheet's file and text.
    pub style_sheets: Vec<(String, Arc<str>)>,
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
    /// Every locale's messages in the build, by locale, read once with it.
    pub messages: Arc<Value>,
    /// The marks a document is handed, kept once worked out.
    pub stamps: Stamps,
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

impl PageRefresh {
    /// Reads the manifest and the files it names from a build output, to be swapped as `swap`
    /// says.
    pub fn read(output_directory: &Path, swap: Arc<SwapSettings>) -> Result<Self> {
        let manifest_text = std::fs::read_to_string(output_directory.join(MANIFEST_FILE))?;
        let manifest_value: Value = serde_json::from_str(&manifest_text)?;
        let manifest = Manifest::deserialize(&manifest_value)?;
        let mut refresh = Self {
            manifest_stamp: manifest_stamp(&manifest_value),
            messages: Arc::new(read_locales(output_directory)),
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
        refresh.icon_files = icon_paths(&manifest.icons)
            .chain(manifest.action_icons())
            .collect();
        refresh.manifest_entry_count = manifest.content_scripts.len();
        refresh.entries = manifest.content_scripts;
        refresh.collect_entries(Known::default(), None)?;
        let service_worker = manifest.background.as_ref();
        if let Some(file) = service_worker.and_then(|entry| entry.service_worker.as_deref()) {
            refresh.background = Some(Script::read(output_directory, file)?);
        }
        refresh.manifest = manifest_value;
        let scripts = refresh
            .content_scripts()
            .chain(&refresh.background)
            .map(|script| script.file.as_str());
        refresh.loaded_files = assets::loaded_files(output_directory, &refresh.manifest, scripts);
        refresh.tag_copies();
        refresh.pages = read_pages(output_directory)?;
        if let Some(entry) = &manifest.background {
            refresh.read_background_document(entry);
        }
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
        self.stamps = Stamps::default();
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
                    (file.clone(), text.into())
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
        self.style_expression = style_expression(&self.style_sheets)?;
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
        let is_same_list = self.registered() == registered.as_slice();
        if is_same_list {
            return Ok(self.clone());
        }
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
        let is_unchanged = self.registered() == present.as_slice();
        if is_unchanged {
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

    /// Every content script, in the page's own context first, and those the extension injects.
    pub fn content_scripts(&self) -> impl Iterator<Item = &Script> {
        self.page_scripts
            .iter()
            .chain(&self.injected_scripts)
            .chain(&self.isolated_scripts)
    }

    /// The source of the content script or background built as `file`.
    pub fn script_source(&self, file: &str) -> Option<&str> {
        self.content_scripts()
            .chain(&self.background)
            .find(|script| script.file == file)
            .map(|script| &*script.source)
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
        // The browser runs the copy it loaded in a reloaded tab until the extension is reloaded,
        // and a background document until then too
        // Chromium, whose contexts are in reach, ignores a document beside its service worker
        let is_document_file = !is_extension_reachable && self.background_files.contains(file);
        let is_loaded_copy_kept = self.is_tab_reloading_script(file) || is_document_file;
        if is_loaded_copy_kept {
            return false;
        }
        is_page_file
            || self.is_asset(file)
            || self.is_extension_page_file(file)
            || is_descriptive_manifest_change
            || (is_extension_reachable && is_extension_file)
    }

    /// Whether the browser reads `file` off disk each time it is asked for, so a new copy needs
    /// neither a swap nor a reload.
    pub fn is_asset(&self, file: &str) -> bool {
        let is_handed_over = self.style_files.contains(file) || self.is_extension_page_file(file);
        !is_handed_over && assets::is_asset(file, &self.loaded_files)
    }

    /// Whether `file` is a content script whose tabs are reloaded instead of swapped.
    pub fn is_tab_reloading_script(&self, file: &str) -> bool {
        self.swap.is_reloaded_for(file)
            && self
                .entries
                .iter()
                .any(|entry| entry.scripts.iter().any(|script| script == file))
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
            stamps: Stamps::default(),
            ..self
        }
    }

    /// The same refresh for an extension reload that applies `changed_files`: the tabs running a
    /// never-swapped script among them are reloaded after it, or, when the reload itself starts
    /// every content script in the open tabs again, the tabs running any never-swapped script.
    #[must_use]
    pub fn for_reload(&self, changed_files: &[String], is_every_script_restarted: bool) -> Self {
        let reload_files = self
            .entries
            .iter()
            .flat_map(|entry| &entry.scripts)
            .filter(|file| self.swap.is_reloaded_for(file))
            .filter(|file| is_every_script_restarted || changed_files.contains(file))
            .cloned()
            .collect();
        Self {
            reload_files,
            ..self.clone()
        }
    }

    /// Whether a tab whose top frame is at `url` runs one of `reload_files`, so the tab is
    /// reloaded.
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
                .any(|file| self.reload_files.contains(file));
            is_reloading && entry.is_on(frame)
        })
    }

    /// The page the extension shows in place of the browser's new tab, if any.
    pub fn new_tab_page(&self) -> Option<&str> {
        self.manifest
            .pointer("/chrome_url_overrides/newtab")
            .and_then(Value::as_str)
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
