//! The background of a build without a service worker: Firefox runs `background.scripts` or a
//! `background.page` in both manifest versions, in a document no debugger swaps.

use std::collections::BTreeSet;

use crate::extension::pages::walk_scripts;
use crate::extension::refresh::manifest::BackgroundEntry;
use crate::extension::refresh::PageRefresh;

impl PageRefresh {
    /// Notes every file the background document runs, so a change to one reloads the extension,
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
