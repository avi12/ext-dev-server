//! What a built file is to the extension, and which pages a change to it touches.

use crate::extension::refresh::manifest::ManifestView;
use serde::Deserialize;

use crate::error::Result;
use crate::extension::content_scripts::{is_pattern_match, FrameUrl};
use crate::extension::refresh::locales::is_locale_file;
use crate::extension::refresh::script::hash_of;
use crate::extension::refresh::{assets, PageRefresh, Script, Stamps, MANIFEST_FILE};

const USER_SCRIPTS_PERMISSION: &str = "userScripts";

impl PageRefresh {
    /// The source of the content script or background built as `file`.
    pub fn script_source(&self, file: &str) -> Option<&str> {
        self.content_scripts()
            .chain(&self.background)
            .chain(&self.background_modules)
            .find(|script| script.file == file)
            .map(|script| &*script.source)
    }

    /// Whether the extension may register user scripts.
    pub fn is_user_scripts_permitted(&self) -> bool {
        self.is_permitted(USER_SCRIPTS_PERMISSION)
    }

    /// Whether the manifest asks for `name`, optionally or not.
    pub fn is_permitted(&self, name: &str) -> bool {
        ManifestView::deserialize(&self.manifest).is_ok_and(|manifest| {
            let mut permissions = manifest
                .permissions
                .iter()
                .chain(&manifest.optional_permissions);
            permissions.any(|permission| *permission == name)
        })
    }

    /// The registered user script files and those of `changed` the build has, each named after
    /// its text.
    pub fn scripts_run_by_file(&self, changed: &[String]) -> Result<Vec<Script>> {
        let others = changed
            .iter()
            .filter(|file| !self.user_script_files.contains(*file));
        self.user_script_files
            .iter()
            .chain(others)
            .filter(|file| self.output_directory.join(file).is_file())
            .map(|file| {
                let mut script = Script::read(&self.output_directory, file)?;
                script.tag(hash_of(&script.source));
                Ok(script)
            })
            .collect()
    }

    /// Whether `file` is the service worker's script or a module it imports.
    pub fn is_background(&self, file: &str) -> bool {
        self.background
            .iter()
            .chain(&self.background_modules)
            .any(|script| script.file == file)
    }

    /// Whether the background runs `file`: the service worker where the extension's contexts are
    /// in reach, else the document of a background without one.
    pub fn is_run_by_background(&self, file: &str, is_extension_reachable: bool) -> bool {
        if is_extension_reachable {
            self.is_background(file)
        } else {
            self.background_files.contains(file)
        }
    }

    /// Whether a new copy of `file` can be put in place in the running browser, with the
    /// extension's background in reach or not, and the loaded manifest's stamp. Every driver
    /// reaches the content scripts' own worlds.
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
        let is_isolated = self
            .isolated_scripts
            .iter()
            .any(|script| script.file == file);
        let is_extension_file = self.is_background(file)
            || self.user_script_files.contains(file)
            || self.icon_files.contains(file);
        let is_descriptive_manifest_change =
            file == MANIFEST_FILE && self.manifest_stamp == loaded_stamp;
        // Chromium, whose contexts are in reach, ignores a document beside its service worker
        let is_document_file = !is_extension_reachable && self.background_files.contains(file);
        // The browser runs the copy it loaded in a reloaded tab until the extension is reloaded
        if self.is_tab_reloading_script(file) {
            return false;
        }
        // Chromium's stand-ins are set from the background
        let is_ruleset = self.rulesets.iter().any(|ruleset| ruleset.file == file);
        let is_applied_in_place = (self.swap.in_place.should_apply_locales && is_locale_file(file))
            || (is_ruleset && (self.background.is_some() || !is_extension_reachable));
        // A swapped content script carries what it imports at runtime
        let is_lazy = self.lazy_files().any(|lazy| lazy == file);
        // A restarted background document reads every file it runs anew
        is_document_file
            || is_lazy
            || is_page_file
            || is_isolated
            || is_applied_in_place
            || self.is_asset(file)
            || self.is_extension_page_file(file)
            || is_descriptive_manifest_change
            || (is_extension_reachable && is_extension_file)
    }

    /// Whether the browser reads `file` off disk each time it is asked for, so a new copy needs
    /// neither a swap nor a reload.
    pub fn is_asset(&self, file: &str) -> bool {
        let is_handed_over = self.style_files.contains(file)
            || self.is_extension_page_file(file)
            || self.user_script_files.contains(file)
            || self.is_background(file)
            || self.background_files.contains(file)
            || self.lazy_files().any(|lazy| lazy == file)
            || self.content_scripts().any(|script| script.file == file);
        !is_handed_over && assets::is_asset(file, &self.loaded_files)
    }

    /// Whether `file` is a script nothing holds, which the browser reads each time it is asked to
    /// run it (`scripting.executeScript`, a `<script>` a content script adds).
    pub fn is_run_on_request(&self, file: &str) -> bool {
        let is_script = [".js", ".mjs", ".cjs"]
            .iter()
            .any(|extension| file.ends_with(extension));
        is_script && self.is_asset(file)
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

    /// The same refresh for pages whose isolated scripts a reload has already started.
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
        let overrides = ManifestView::deserialize(&self.manifest).ok()?;
        overrides.chrome_url_overrides?.newtab
    }

    /// Whether the content scripts run on `url`.
    pub fn is_matching(&self, url: &str) -> bool {
        self.matches
            .iter()
            .any(|pattern| is_pattern_match(pattern, url))
    }
}
