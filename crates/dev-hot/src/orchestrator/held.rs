//! What a rebuild could not apply while one of the extension's jobs ran: the files whose swap or
//! reload would have cut the job off, and the updates of the pages the jobs run in. They are
//! applied together, from the latest build, the moment the jobs end.

use std::collections::BTreeSet;

use tokio::time::Instant;

use crate::extension::pages::PageUpdate;
use crate::extension::refresh::PageRefresh;
use crate::orchestrator::Build;

/// The changes held back while a job runs.
#[derive(Debug)]
pub(super) struct Held {
    /// When the first of them was held.
    pub(super) since: Instant,
    changed_files: BTreeSet<String>,
    removed_files: BTreeSet<String>,
    /// The latest build, which the held changes are applied from.
    refresh: PageRefresh,
    pages: Vec<PageUpdate>,
}

impl Held {
    /// Nothing held yet, from the build `refresh`.
    pub(super) fn new(refresh: PageRefresh) -> Self {
        Self {
            since: Instant::now(),
            changed_files: BTreeSet::new(),
            removed_files: BTreeSet::new(),
            refresh,
            pages: Vec::new(),
        }
    }

    /// Takes `refresh` as the latest build.
    pub(super) fn follow(&mut self, refresh: &PageRefresh) {
        self.refresh.clone_from(refresh);
    }

    /// Holds output files of the latest build, and the files it removed.
    pub(super) fn files<'files>(
        &mut self,
        changed: impl IntoIterator<Item = &'files String>,
        removed: impl IntoIterator<Item = &'files String>,
    ) {
        self.changed_files.extend(changed.into_iter().cloned());
        self.removed_files.extend(removed.into_iter().cloned());
    }

    /// Holds page updates; a page keeps its latest one.
    pub(super) fn pages(&mut self, updates: Vec<PageUpdate>) {
        for update in updates {
            self.pages.retain(|held| held.file != update.file);
            self.pages.push(update);
        }
    }

    /// The held changes as one build, and the held page updates.
    pub(super) fn into_build(self) -> (Build, Vec<PageUpdate>) {
        let build = Build {
            changed_files: self.changed_files.into_iter().collect(),
            removed_files: self.removed_files.into_iter().collect(),
            refresh: self.refresh,
        };
        (build, self.pages)
    }

    /// Takes in a build applied while nothing runs any more: its files join the held ones, so
    /// one pass applies both.
    pub(super) fn merged_into(self, build: Build) -> (Build, Vec<PageUpdate>) {
        let Build {
            changed_files,
            removed_files,
            refresh,
        } = build;
        let mut held = self;
        held.files(&changed_files, &removed_files);
        held.refresh = refresh;
        held.into_build()
    }
}

#[cfg(test)]
mod tests {
    use crate::extension::pages::PageAction;
    use crate::orchestrator::held::*;

    fn update(file: &str, action: PageAction) -> PageUpdate {
        PageUpdate {
            file: file.to_owned(),
            action,
            style_expression: String::new(),
        }
    }

    #[test]
    fn a_page_keeps_its_latest_update_and_files_merge() {
        let mut held = Held::new(PageRefresh::default());
        held.pages(vec![update("offscreen.html", PageAction::Styles)]);
        held.pages(vec![update("offscreen.html", PageAction::Reload)]);
        held.files(&["background.js".to_owned()], &[]);
        let later = Build {
            changed_files: vec!["background.js".to_owned(), "manifest.json".to_owned()],
            removed_files: vec!["chunks/old.js".to_owned()],
            refresh: PageRefresh::default(),
        };
        let (build, pages) = held.merged_into(later);
        assert_eq!(build.changed_files, ["background.js", "manifest.json"]);
        assert_eq!(build.removed_files, ["chunks/old.js"]);
        assert_eq!(pages, [update("offscreen.html", PageAction::Reload)]);
    }
}
