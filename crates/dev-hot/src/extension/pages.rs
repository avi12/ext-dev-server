//! The extension's own pages: the popup, options, new tab, side panel, offscreen documents and any
//! other HTML page in the build. Each rebuild works out which pages it touched and how each takes
//! the change: its stylesheets swapped in place, a reload in place that keeps the scroll position,
//! a Svelte hot update that keeps component state (`hot`), or, for a page the extension keeps
//! alive in the background, closing it so the extension makes a fresh one.

pub(crate) mod expressions;
pub mod hot;
mod scan;
mod swapper;

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub use self::swapper::PageSwapper;
use crate::error::Result;

const PAGE_EXTENSION: &str = ".html";
const STYLESHEET_EXTENSION: &str = ".css";

/// How a page takes a change to its scripts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PagePolicy {
    /// Reloads the page in place, keeping its scroll position.
    #[default]
    Reload,
    /// Swaps changed Svelte components in place, keeping state; reloads what has no HMR boundary.
    Hot,
}

/// What the project says about its pages.
#[derive(Debug, Clone, Default)]
pub struct PageSettings {
    /// Each page's policy by its path in the build (`popup.html`); others reload.
    pub policies: BTreeMap<String, PagePolicy>,
    /// Pages the extension keeps open in the background: touched only when their own output
    /// changed, and then closed.
    pub keep_alive: BTreeSet<String>,
    /// The project root, where the hot compiler runs.
    pub project_root: PathBuf,
    /// Where each page's source lives, as `<name>/index.html` or `<name>.html`.
    pub entrypoints_directory: PathBuf,
    /// The browser being built for, as `import.meta.env.BROWSER` reads it.
    pub browser: String,
}

impl PageSettings {
    /// The policy of the page built as `file`.
    pub fn policy(&self, file: &str) -> PagePolicy {
        self.policies.get(file).copied().unwrap_or_default()
    }

    /// The pages that run hot.
    fn hot_pages(&self) -> impl Iterator<Item = &str> {
        self.policies
            .iter()
            .filter(|(_, policy)| **policy == PagePolicy::Hot)
            .map(|(file, _)| file.as_str())
    }
}

/// One HTML page of the build and everything it loads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtensionPage {
    /// Its path in the build, such as `popup.html`.
    pub file: String,
    /// The module and classic scripts its HTML starts.
    pub entry_scripts: Vec<String>,
    /// The stylesheets its HTML links, in order.
    pub stylesheets: Vec<String>,
    /// The page, its scripts, the modules they import and its stylesheets.
    pub files: BTreeSet<String>,
    /// Identifies what the page runs, its stylesheets aside.
    pub script_stamp: u64,
    /// Identifies its stylesheets.
    pub style_stamp: u64,
}

fn read_text(output_directory: &Path, file: &str) -> String {
    std::fs::read_to_string(output_directory.join(file)).unwrap_or_default()
}

/// Every `.html` file under `directory`, as a path in the build.
fn html_files(directory: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(next)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let relative = path.strip_prefix(directory).unwrap_or(&path);
            let file = relative.to_string_lossy().replace('\\', "/");
            if file.ends_with(PAGE_EXTENSION) {
                found.push(file);
            }
        }
    }
    found.sort();
    Ok(found)
}

impl ExtensionPage {
    /// Reads the page built as `file` and follows its scripts' imports.
    fn read(output_directory: &Path, file: &str) -> Self {
        let html = read_text(output_directory, file);
        let links = scan::page_links(file, &html);
        let mut scripts = DefaultHasher::new();
        scan::without_file_references(&html).hash(&mut scripts);
        let mut files: BTreeSet<String> = links.stylesheets.iter().cloned().collect();
        files.insert(file.to_owned());
        let started = links.scripts.iter().chain(&links.preloads).cloned();
        walk_scripts(output_directory, started.collect(), &mut files, |source| {
            scan::without_source_map(source).hash(&mut scripts);
        });
        let mut styles = DefaultHasher::new();
        for stylesheet in &links.stylesheets {
            (stylesheet, read_text(output_directory, stylesheet)).hash(&mut styles);
        }
        Self {
            file: file.to_owned(),
            entry_scripts: links.scripts,
            stylesheets: links.stylesheets,
            files,
            script_stamp: scripts.finish(),
            style_stamp: styles.finish(),
        }
    }
}

/// Adds the `pending` scripts and the modules they import to `files`, handing `visit` the source
/// of each one not listed yet.
pub(crate) use scan::imported_scripts;

pub(crate) fn walk_scripts(
    output_directory: &Path,
    mut pending: Vec<String>,
    files: &mut BTreeSet<String>,
    mut visit: impl FnMut(&str),
) {
    while let Some(script) = pending.pop() {
        if !files.insert(script.clone()) {
            continue;
        }
        let source = read_text(output_directory, &script);
        pending.extend(scan::imported_files(&script, &source));
        visit(&source);
    }
}

/// Every page of the build output.
pub fn read_pages(output_directory: &Path) -> Result<Vec<ExtensionPage>> {
    let files = html_files(output_directory)?;
    Ok(files
        .iter()
        .map(|file| ExtensionPage::read(output_directory, file))
        .collect())
}

/// How one open page takes a rebuild.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageAction {
    /// Its stylesheets are swapped in place.
    Styles,
    /// It reloads in place, keeping its scroll position.
    Reload,
    /// The changed components are swapped in place, and its stylesheets too; any expression that
    /// does not answer `"ok"` reloads it instead.
    Hot {
        /// One per changed component.
        expressions: Vec<String>,
    },
    /// The extension keeps it alive and makes it again, so it is closed.
    Close,
    /// A hot page that doesn't run its bundle yet reloads onto it.
    Join,
}

impl PageAction {
    /// How the dev log names it.
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Styles => "stylesheets swapped",
            Self::Reload => "reloaded",
            Self::Hot { .. } => "hot updated",
            Self::Close => "closed",
            Self::Join => "joined its hot bundle",
        }
    }
}

/// What one page is handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageUpdate {
    /// Its path in the build.
    pub file: String,
    /// How it takes the change.
    pub action: PageAction,
    /// Swaps its stylesheets for the rebuilt ones, in the page.
    pub style_expression: String,
}

/// What a rebuild hands the open extension pages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PagePlan {
    /// One per touched page.
    pub updates: Vec<PageUpdate>,
}

impl PagePlan {
    /// The update for the page open at `path` (`popup.html?tab=1`), if it was touched.
    pub fn update_for(&self, path: &str) -> Option<&PageUpdate> {
        let file = path.split(['?', '#']).next().unwrap_or_default();
        self.updates.iter().find(|update| update.file == file)
    }

    /// Runs `statements` after each planned page's stylesheets are swapped.
    pub fn append_to_style_swaps(&mut self, statements: &str) {
        for update in &mut self.updates {
            if !update.style_expression.is_empty() {
                update.style_expression = format!("{};{statements}", update.style_expression);
            }
        }
    }

    /// Whether no page was touched.
    pub fn is_empty(&self) -> bool {
        self.updates.is_empty()
    }

    /// Logs how each touched page takes the change.
    pub fn announce(&self) {
        for update in &self.updates {
            tracing::info!("{}: {}", update.file, update.action.label());
        }
    }
}

/// What part of a page a rebuild changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Touched {
    Styles,
    Scripts,
}

/// The pages a rebuild changed, and whether their scripts did, against the script stamps of the
/// build before.
fn touched_pages<'page>(
    pages: &'page [ExtensionPage],
    previous: &BTreeMap<String, u64>,
    changed: &BTreeSet<&str>,
) -> Vec<(&'page ExtensionPage, Touched)> {
    pages
        .iter()
        .filter(|page| {
            page.files
                .iter()
                .any(|file| changed.contains(file.as_str()))
        })
        .map(|page| {
            let is_same_scripts = previous.get(&page.file) == Some(&page.script_stamp);
            let touched = if is_same_scripts {
                Touched::Styles
            } else {
                Touched::Scripts
            };
            (page, touched)
        })
        .collect()
}

/// Whether `file` is a stylesheet.
pub(crate) fn is_stylesheet(file: &str) -> bool {
    file.ends_with(STYLESHEET_EXTENSION)
}

#[cfg(test)]
mod tests;
