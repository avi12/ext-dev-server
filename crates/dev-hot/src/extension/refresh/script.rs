//! The built scripts, each copy named after the build it came from so its code is told apart by
//! its script URL.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use crate::error::Result;
use crate::extension::refresh::{marks, PageRefresh};

/// Tags the file name of a copy the dev server hands a page with the build it came from, so each
/// copy's code is told apart by its script URL.
pub const BUILD_QUERY: &str = "ext-dev-build";

/// What a built script's copy name is appended as.
const SOURCE_URL_LINE: &str = "\n//# sourceURL=";

/// Ends a built script that has a source map.
const SOURCE_MAP_COMMENT: &str = "//# sourceMappingURL=";

/// The two spellings of the strict mode directive, which counts only as a script's first statement.
const STRICT_DIRECTIVES: [&str; 2] = ["\"use strict\";", "'use strict';"];

/// One built script and the source it is evaluated as.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Script {
    /// The output file, as the manifest names it.
    pub file: String,
    /// Its text, named after the copy for the debugger.
    pub source: Arc<str>,
    /// The script URL this copy's code runs from: the file tagged with the build.
    pub copy: String,
}

impl Script {
    pub(super) fn read(output_directory: &Path, file: &str) -> Result<Self> {
        Ok(Self {
            file: file.to_owned(),
            source: std::fs::read_to_string(output_directory.join(file))?.into(),
            copy: String::new(),
        })
    }

    /// Identifies the script's text, whatever build its copy is named after.
    pub fn text_hash(&self) -> u64 {
        let named = self.source.rsplit_once(SOURCE_URL_LINE);
        hash_of(&named.map_or(&*self.source, |(text, _name)| text))
    }

    /// Takes the copy's name off the source again.
    fn untag(&mut self) {
        let named = self.source.rsplit_once(SOURCE_URL_LINE);
        if let Some(text) = named.map(|(text, _name)| Arc::from(text)) {
            self.source = text;
        }
    }

    /// Puts `prelude` first, after the directive that has to stay first to count.
    fn prepend(&mut self, prelude: &str) {
        let text = self.source.trim_start_matches('\u{feff}');
        let is_strict = STRICT_DIRECTIVES
            .iter()
            .any(|directive| text.starts_with(directive));
        let [directive, _] = STRICT_DIRECTIVES;
        let directive = if is_strict { directive } else { "" };
        self.source = format!("{directive}{prelude}{text}").into();
    }

    /// Names the copy after the build `tag`.
    pub(super) fn tag(&mut self, tag: u64) {
        self.copy = format!("{}?{BUILD_QUERY}={tag:x}", self.file);
        self.source = format!("{}{SOURCE_URL_LINE}{}", self.source, self.copy).into();
    }
}

/// Whether `built`, which may name its copy after its text, is the script the browser runs as
/// `running`.
pub fn is_same_source(built: &str, running: &str) -> bool {
    let built = built.trim_start_matches('\u{feff}');
    built
        .strip_prefix(running.trim_start_matches('\u{feff}'))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(SOURCE_URL_LINE))
}

/// What an earlier refresh already read, reused when its entries are collected again.
#[derive(Default)]
pub(super) struct Known {
    pub(super) scripts: Vec<Script>,
    pub(super) style_sheets: Vec<(String, Arc<str>)>,
}

impl Known {
    pub(super) fn take_script(&mut self, file: &str) -> Option<Script> {
        let i_script = self.scripts.iter().position(|script| script.file == file)?;
        Some(self.scripts.swap_remove(i_script))
    }

    pub(super) fn take_style_sheet(&mut self, file: &str) -> Option<(String, Arc<str>)> {
        let i_sheet = self
            .style_sheets
            .iter()
            .position(|(known, _)| known == file)?;
        Some(self.style_sheets.swap_remove(i_sheet))
    }
}

pub(super) fn hash_of(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

impl PageRefresh {
    /// Whether every script the browser runs of its own accord has a source map.
    pub fn is_source_mapped(&self) -> bool {
        self.page_scripts
            .iter()
            .chain(&self.isolated_scripts)
            .chain(&self.background)
            .chain(&self.background_modules)
            .all(|script| script.source.contains(SOURCE_MAP_COMMENT))
    }

    fn scripts_mut(&mut self) -> impl Iterator<Item = &mut Script> {
        self.page_scripts
            .iter_mut()
            .chain(&mut self.isolated_scripts)
            .chain(&mut self.injected_scripts)
            .chain(&mut self.background)
    }

    /// Runs `prelude`, statements on one line, ahead of every script of the extension's own
    /// contexts, and names the copies anew. The built lines keep their numbers.
    pub fn prepend_to_extension_scripts(&mut self, prelude: &str) {
        for script in self.scripts_mut() {
            script.untag();
        }
        for script in self.isolated_scripts.iter_mut().chain(&mut self.background) {
            script.prepend(prelude);
        }
        self.tag_copies();
    }

    /// Gives each content script `edit` has a new text for (a one-line prelude and the text after
    /// it) that text, and names the copies anew.
    pub(super) fn rewrite_content_scripts(
        &mut self,
        edit: impl Fn(&str, &str) -> Option<(&'static str, String)>,
    ) {
        for script in self.scripts_mut() {
            script.untag();
        }
        for script in self.scripts_mut() {
            if let Some((prelude, source)) = edit(&script.file, &script.source) {
                script.source = source.into();
                script.prepend(prelude);
            }
        }
        self.tag_copies();
    }

    /// Runs `prelude`, statements on one line, ahead of the service worker's script alone.
    pub fn prepend_to_background(&mut self, prelude: &str) {
        for script in self.scripts_mut() {
            script.untag();
        }
        if let Some(background) = &mut self.background {
            background.prepend(prelude);
        }
        self.tag_copies();
    }

    /// Names every copy after the build, which the same files always give the same tag.
    pub(super) fn tag_copies(&mut self) {
        let texts: Vec<&str> = self
            .page_scripts
            .iter()
            .chain(&self.isolated_scripts)
            .chain(&self.injected_scripts)
            .chain(&self.background)
            .map(|script| &*script.source)
            .collect();
        let tag = hash_of(&(&self.style_sheets, texts));
        self.build_tag = tag;
        self.stamps = marks::Stamps::default();
        for script in self.scripts_mut() {
            script.tag(tag);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::extension::refresh::script::{is_same_source, Script};

    #[test]
    fn a_prelude_goes_first_and_keeps_strict_mode() {
        let mut script = Script {
            file: "a.js".to_owned(),
            source: "'use strict';run();".into(),
            copy: String::new(),
        };
        script.prepend("before();");
        let prepended = "\"use strict\";before();'use strict';run();";
        assert_eq!(&*script.source, prepended);
        script.tag(1);
        script.untag();
        assert_eq!(&*script.source, prepended);
    }

    #[test]
    fn a_stored_script_of_an_earlier_build_is_told_apart() {
        let built = "run(2);\n//# sourceURL=background.js?ext-dev-build=1";
        assert!(is_same_source(built, "run(2);"));
        assert!(is_same_source("run(2);", "run(2);"));
        assert!(!is_same_source(built, "run(1);"));
        assert!(!is_same_source(built, "run("));
    }
}
