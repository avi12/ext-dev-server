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
            .all(|script| script.source.contains(SOURCE_MAP_COMMENT))
    }

    fn scripts_mut(&mut self) -> impl Iterator<Item = &mut Script> {
        self.page_scripts
            .iter_mut()
            .chain(&mut self.isolated_scripts)
            .chain(&mut self.injected_scripts)
            .chain(&mut self.background)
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
    use crate::extension::refresh::script::is_same_source;

    #[test]
    fn a_stored_script_of_an_earlier_build_is_told_apart() {
        let built = "run(2);\n//# sourceURL=background.js?ext-dev-build=1";
        assert!(is_same_source(built, "run(2);"));
        assert!(is_same_source("run(2);", "run(2);"));
        assert!(!is_same_source(built, "run(1);"));
        assert!(!is_same_source(built, "run("));
    }
}
