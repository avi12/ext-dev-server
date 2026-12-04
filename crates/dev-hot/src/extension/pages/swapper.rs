//! Decides, per rebuild, what each touched extension page is handed, and keeps the hot pages'
//! bundles current for the browser to serve.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::watch;

use crate::driver::BrowserDriver;
use crate::extension::pages::hot::{HotCompiler, HotScripts};
use crate::extension::pages::{
    expressions, scan, touched_pages, ExtensionPage, PageAction, PagePlan, PagePolicy,
    PageSettings, PageUpdate, Touched, PAGE_EXTENSION,
};
use crate::extension::refresh::PageRefresh;
use crate::types::RelPath;

const SVELTE_EXTENSION: &str = ".svelte";
const SOURCE_INDEX_PAGE: &str = "index.html";

/// The running hot compiler and what it last bundled.
struct Hot {
    compiler: HotCompiler,
    served: watch::Sender<Option<Arc<HotScripts>>>,
    /// The Svelte components each hot page's bundle compiled, by page.
    modules: BTreeMap<String, BTreeSet<String>>,
}

/// What the extension's pages are handed on each rebuild.
pub struct PageSwapper {
    settings: PageSettings,
    /// What each page ran as of the build before, its stylesheets aside.
    script_stamps: BTreeMap<String, u64>,
    hot: Option<Hot>,
}

fn script_stamps(pages: &[ExtensionPage]) -> BTreeMap<String, u64> {
    pages
        .iter()
        .map(|page| (page.file.clone(), page.script_stamp))
        .collect()
}

impl PageSwapper {
    /// Pages handled per `settings`, as `loaded` built them.
    pub fn new(settings: PageSettings, loaded: &PageRefresh) -> Self {
        Self {
            settings,
            script_stamps: script_stamps(&loaded.pages),
            hot: None,
        }
    }

    /// Starts the hot compiler and has `driver` serve its bundles, when a page runs hot and the
    /// browser can serve them; otherwise those pages reload.
    pub async fn start<D: BrowserDriver>(&mut self, driver: &D, loaded: &PageRefresh) {
        if self.settings.hot_pages().next().is_none() {
            return;
        }
        let (served, receiver) = watch::channel(None);
        if !driver.serve_hot_scripts(receiver) {
            tracing::warn!("This browser can't serve hot pages - they reload instead");
            return;
        }
        let compiler = match HotCompiler::spawn(&self.settings.project_root) {
            Ok(compiler) => compiler,
            Err(error) => {
                tracing::warn!("The hot compiler didn't start ({error}) - hot pages reload");
                return;
            }
        };
        self.hot = Some(Hot {
            compiler,
            served,
            modules: BTreeMap::new(),
        });
        self.bundle(loaded).await;
        if let Err(error) = driver.publish_build().await {
            tracing::warn!("the hot bundles weren't published: {error}");
        }
        self.join_open_pages(driver, loaded).await;
    }

    /// A hot page opened before its bundle was served, such as one the browser started on, runs
    /// the built script, which no component can be swapped into, so it is reloaded onto the bundle
    /// before there is any state to lose.
    async fn join_open_pages<D: BrowserDriver>(&self, driver: &D, loaded: &PageRefresh) {
        let Some(hot) = &self.hot else {
            return;
        };
        let updates = loaded
            .pages
            .iter()
            .filter(|page| hot.modules.contains_key(&page.file))
            .map(|page| PageUpdate {
                file: page.file.clone(),
                action: PageAction::Join,
                style_expression: String::new(),
            })
            .collect();
        if let Err(error) = driver.refresh_extension_pages(&PagePlan { updates }).await {
            tracing::warn!("open hot pages keep the built script until they reload: {error}");
        }
    }

    /// The script the source of `page` starts, under the entrypoints directory.
    async fn source_entry(&self, page: &str) -> Option<PathBuf> {
        let name = page.strip_suffix(PAGE_EXTENSION)?;
        let directory = self.settings.entrypoints_directory.clone();
        let candidates = [format!("{name}/{SOURCE_INDEX_PAGE}"), page.to_owned()];
        let finding = tokio::task::spawn_blocking(move || {
            candidates.into_iter().find_map(|source| {
                let html = std::fs::read_to_string(directory.join(&source)).ok()?;
                let links = scan::page_links(&source, &html);
                links.scripts.first().map(|script| directory.join(script))
            })
        });
        finding.await.ok().flatten()
    }

    /// Bundles every hot page of `refresh` and serves the bundles in place of their entry scripts.
    async fn bundle(&mut self, refresh: &PageRefresh) {
        let mut hot_pages: Vec<(&ExtensionPage, PathBuf)> = Vec::new();
        for page in &refresh.pages {
            let is_hot = self.settings.policy(&page.file) == PagePolicy::Hot;
            if !is_hot {
                continue;
            }
            if let Some(entry) = self.source_entry(&page.file).await {
                hot_pages.push((page, entry));
            }
        }
        let Some(hot) = &mut self.hot else {
            return;
        };
        let mut scripts = HotScripts::new();
        for (page, entry) in hot_pages {
            let Some(script) = page.entry_scripts.first() else {
                continue;
            };
            let manifest_version = refresh.manifest.get("manifest_version");
            let browser = &self.settings.browser;
            match hot.compiler.bundle(&entry, browser, manifest_version).await {
                Ok(bundle) => {
                    scripts.insert(script.clone(), Arc::from(bundle.body));
                    hot.modules.insert(page.file.clone(), bundle.modules);
                }
                Err(error) => {
                    tracing::warn!("{} can't run hot: {error}", page.file);
                    hot.modules.remove(&page.file);
                }
            }
        }
        hot.served.send_replace(Some(Arc::new(scripts)));
    }

    /// The hot update of `page` for the changed `sources`, when each one is one of its components
    /// (or a stylesheet, which swaps anyway).
    async fn hot_update(&mut self, page: &str, sources: &[RelPath]) -> Option<Vec<String>> {
        let hot = self.hot.as_mut()?;
        let modules = hot.modules.get(page)?;
        let mut components = Vec::new();
        for source in sources.iter().map(RelPath::as_str) {
            if crate::extension::pages::is_stylesheet(source) {
                continue;
            }
            let is_component = source.ends_with(SVELTE_EXTENSION) && modules.contains(source);
            if !is_component {
                return None;
            }
            components.push(source);
        }
        if components.is_empty() {
            return None;
        }
        match hot.compiler.update(&components).await {
            Ok(expressions) => Some(expressions),
            Err(error) => {
                tracing::info!("{page} reloads: {error}");
                None
            }
        }
    }

    async fn action(
        &mut self,
        page: &ExtensionPage,
        touched: Touched,
        sources: &[RelPath],
    ) -> PageAction {
        if self.settings.keep_alive.contains(&page.file) {
            return PageAction::Close;
        }
        let is_styles_only = touched == Touched::Styles;
        if is_styles_only {
            return PageAction::Styles;
        }
        let is_hot = self.settings.policy(&page.file) == PagePolicy::Hot;
        if !is_hot {
            return PageAction::Reload;
        }
        match self.hot_update(&page.file, sources).await {
            Some(expressions) => PageAction::Hot { expressions },
            None => PageAction::Reload,
        }
    }

    /// What the open pages are handed for a rebuild into `refresh` that changed `changed` (paths in
    /// the build) from the edits of `sources`. The hot bundles are brought up to date first, so a
    /// page that reloads gets the rebuilt one.
    pub async fn plan(
        &mut self,
        refresh: &PageRefresh,
        changed: &BTreeSet<&str>,
        sources: &[RelPath],
    ) -> PagePlan {
        let touched = touched_pages(&refresh.pages, &self.script_stamps, changed);
        let mut plan = PagePlan::default();
        for (page, part) in &touched {
            let action = self.action(page, *part, sources).await;
            let Ok(style_expression) =
                expressions::swap_styles(&page.stylesheets, page.style_stamp)
            else {
                continue;
            };
            plan.updates.push(PageUpdate {
                file: page.file.clone(),
                action,
                style_expression,
            });
        }
        // A stylesheet change renames the entry script too, so the bundle moves with it
        let is_hot_touched = touched
            .iter()
            .any(|(page, _)| self.settings.policy(&page.file) == PagePolicy::Hot);
        self.follow(refresh, is_hot_touched).await;
        plan
    }

    /// Adds every page of `refresh` to `plan`, each taking rebuilt messages as the project has it
    /// take a change: a hot page runs `expression` in place, a kept-alive one is closed and any
    /// other reloads.
    pub fn include_every_page(&self, plan: &mut PagePlan, refresh: &PageRefresh, expression: &str) {
        for page in &refresh.pages {
            let is_kept_alive = self.settings.keep_alive.contains(&page.file);
            let is_hot = self.settings.policy(&page.file) == PagePolicy::Hot;
            let action = if is_kept_alive {
                PageAction::Close
            } else if is_hot {
                PageAction::Hot {
                    expressions: vec![expression.to_owned()],
                }
            } else {
                PageAction::Reload
            };
            let planned = plan
                .updates
                .iter_mut()
                .find(|update| update.file == page.file);
            let Some(update) = planned else {
                plan.updates.push(PageUpdate {
                    file: page.file.clone(),
                    action,
                    style_expression: String::new(),
                });
                continue;
            };
            match (&mut update.action, action) {
                (PageAction::Hot { expressions }, PageAction::Hot { expressions: first }) => {
                    expressions.splice(0..0, first);
                }
                // Swapped stylesheets alone would leave the loaded messages
                (planned @ PageAction::Styles, action) => *planned = action,
                _ => {}
            }
        }
    }

    /// Takes `refresh` as the build the pages run from now on, rebundling the hot pages when
    /// `is_rebundled`.
    pub async fn follow(&mut self, refresh: &PageRefresh, is_rebundled: bool) {
        self.script_stamps = script_stamps(&refresh.pages);
        if is_rebundled {
            self.bundle(refresh).await;
        }
    }
}
