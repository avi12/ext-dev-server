//! The one loop: a batch of saves, then a build, then the changed files swapped into the running
//! browser. The extension is reloaded only for a manifest change it reads at load. Strictly one build
//! at a time: saves landing during a build queue up and are merged into a single follow-up run.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::{interval, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::changes::watcher::ChangeBatch;
use crate::driver::BrowserDriver;
use crate::error::Result;
use crate::pages::{PageSettings, PageSwapper};
use crate::refresh::PageRefresh;
use crate::types::RelPath;

/// How often a driver that can't intercept loads looks for pages loaded since a swap.
const NEW_PAGE_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// What one build left in the directory the browser loaded the extension from.
#[derive(Debug)]
pub struct Build {
    /// The output files that differ from the build before, as the manifest names them.
    pub changed_files: Vec<String>,
    /// Those of them the build removed, which nothing runs any more.
    pub removed_files: Vec<String>,
    /// What the running browser is handed.
    pub refresh: PageRefresh,
}

/// Builds the extension into the directory the browser loaded it from.
pub trait Builder: Send {
    /// Runs one development build.
    fn build(&mut self) -> impl Future<Output = Result<Build>> + Send;
}

/// What a build did to the running browser.
enum Applied {
    Nothing,
    Repainted,
    Swapped {
        pages: usize,
        extension_pages: usize,
    },
    Reloaded {
        cause: String,
        pages: usize,
    },
}

/// What the browser runs: the manifest the extension was loaded with, and the build swapped in
/// since, which whatever starts from now on is handed.
struct Running {
    manifest_stamp: u64,
    swapped: Option<Arc<PageRefresh>>,
    pages: PageSwapper,
}

/// What the browser was launched with.
#[derive(Debug)]
pub struct Loaded {
    /// The build the extension was loaded from.
    pub refresh: PageRefresh,
    /// How the extension's own pages take a rebuild.
    pub pages: PageSettings,
}

async fn swap<D: BrowserDriver>(
    driver: &D,
    mut refresh: PageRefresh,
    changed_files: &[String],
) -> Result<usize> {
    let background = refresh
        .background
        .as_ref()
        .filter(|background| changed_files.contains(&background.file));
    if let Some(background) = background {
        let is_running = driver.swap_background(background, &refresh.swap).await?;
        if !is_running {
            tracing::info!("The background is asleep - it gets the new build when it wakes");
        }
        // Scripts that hold on to the old background (a port, say) start again in every page
        refresh.rerun_files = refresh
            .swap
            .rerun_after_background_swap
            .iter()
            .cloned()
            .collect();
    }
    let is_icon_changed = changed_files
        .iter()
        .any(|file| refresh.icon_files.contains(file));
    if is_icon_changed && !driver.redraw_icon().await? {
        tracing::info!("The background is asleep - the toolbar icon updates on the next reload");
    }
    // Before the pages: a tab reloaded instead of swapped starts the latest build
    let rerun_files = std::mem::take(&mut refresh.rerun_files);
    driver.intercept_loads(Some(Arc::new(refresh.clone())));
    refresh.rerun_files = rerun_files;
    driver.refresh_pages(&refresh).await
}

/// `refresh` with the content scripts the extension registered at runtime, so they are swapped like
/// the manifest's; as built when they can't be read.
async fn with_registered<D: BrowserDriver>(driver: &D, refresh: PageRefresh) -> PageRefresh {
    let registered = match driver.registered_content_scripts().await {
        Ok(registered) => registered,
        Err(error) => {
            tracing::warn!("the registered content scripts could not be read: {error}");
            return refresh;
        }
    };
    if registered.is_empty() {
        return refresh;
    }
    match refresh.with_registered(registered) {
        Ok(merged) => merged,
        Err(error) => {
            tracing::warn!("the registered content scripts were left out: {error}");
            refresh
        }
    }
}

async fn apply<B: Builder, D: BrowserDriver>(
    builder: &mut B,
    driver: &D,
    running: &mut Running,
    sources: &[RelPath],
) -> Result<Applied> {
    let Build {
        changed_files,
        removed_files,
        refresh,
    } = builder.build().await?;
    if changed_files.is_empty() {
        return Ok(Applied::Nothing);
    }
    if refresh.is_theme {
        driver.repaint_theme(&refresh).await?;
        running.manifest_stamp = refresh.manifest_stamp;
        return Ok(Applied::Repainted);
    }
    let refresh = with_registered(driver, refresh).await;
    let is_extension_reachable = driver.is_extension_reachable();
    let mut present = changed_files
        .iter()
        .filter(|file| !removed_files.contains(file));
    let cause = present
        .clone()
        .find(|file| !refresh.is_swappable(file, is_extension_reachable, running.manifest_stamp));
    let Some(cause) = cause.cloned() else {
        let changed: BTreeSet<&str> = changed_files.iter().map(String::as_str).collect();
        let plan = running.pages.plan(&refresh, &changed, sources).await;
        let is_content_change = present.any(|file| !refresh.is_extension_page_file(file));
        let mut pages = 0;
        if is_content_change {
            let refresh_for_polling = (!driver.is_load_intercepted()).then(|| refresh.clone());
            pages = swap(driver, refresh, &changed_files).await?;
            running.swapped = refresh_for_polling.map(Arc::new);
        }
        let extension_pages = if plan.is_empty() {
            0
        } else {
            driver.refresh_extension_pages(&plan).await?
        };
        return Ok(Applied::Swapped {
            pages,
            extension_pages,
        });
    };
    driver.intercept_loads(None);
    running.pages.follow(&refresh, true).await;
    driver.reload_extension(&refresh).await?;
    running.manifest_stamp = refresh.manifest_stamp;
    running.swapped = None;
    // The reload orphans the open pages' isolated scripts, which can't be revived
    let pages = driver.refresh_pages(&refresh.without_isolated()).await?;
    Ok(Applied::Reloaded { cause, pages })
}

fn report(outcome: Result<Applied>, seconds: f32) {
    match outcome {
        Ok(Applied::Nothing) => tracing::info!("No effective output change ({seconds:.1}s)"),
        Ok(Applied::Repainted) => tracing::info!("Repainted the theme ({seconds:.1}s)"),
        Ok(Applied::Swapped {
            pages,
            extension_pages,
        }) => tracing::info!(
            "Hot swapped, {pages} open page(s) and {extension_pages} extension page(s) included ({seconds:.1}s)"
        ),
        Ok(Applied::Reloaded { cause, pages }) => tracing::info!(
            "{cause} can't be hot swapped - reloaded the extension and swapped {pages} open page(s) ({seconds:.1}s)"
        ),
        Err(error) => tracing::error!("Rebuild failed: {error}"),
    }
}

async fn swap_new_pages<D: BrowserDriver>(driver: &D, refresh: &PageRefresh) {
    match driver.refresh_pages(refresh).await {
        Ok(0) => {}
        Ok(pages) => tracing::info!("Hot swapped {pages} newly loaded page(s)"),
        Err(error) => tracing::warn!("Looking for newly loaded pages failed: {error}"),
    }
}

/// Every path of `batch` and of the batches queued behind it.
fn merged_paths(batch: ChangeBatch, batches: &mut mpsc::Receiver<ChangeBatch>) -> Vec<RelPath> {
    let queued = std::iter::from_fn(|| batches.try_recv().ok());
    let mut paths: Vec<RelPath> = std::iter::once(batch)
        .chain(queued)
        .flat_map(|batch| batch.events)
        .map(|event| event.path)
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// Rebuilds and swaps for every batch of changes until `shutdown` is cancelled or the watcher
/// stops. A failed build or swap is logged and the next save tries again.
pub async fn run<B: Builder, D: BrowserDriver>(
    mut batches: mpsc::Receiver<ChangeBatch>,
    mut builder: B,
    driver: D,
    loaded: Loaded,
    shutdown: CancellationToken,
) {
    let mut pages = PageSwapper::new(loaded.pages, &loaded.refresh);
    pages.start(&driver, &loaded.refresh).await;
    let mut running = Running {
        manifest_stamp: loaded.refresh.manifest_stamp,
        swapped: None,
        pages,
    };
    let mut ticks = interval(NEW_PAGE_POLL_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let batch = tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            batch = batches.recv() => batch,
            _ = ticks.tick(), if running.swapped.is_some() => {
                if let Some(refresh) = &running.swapped {
                    swap_new_pages(&driver, refresh).await;
                }
                continue;
            }
        };
        let Some(batch) = batch else {
            return;
        };
        let sources = merged_paths(batch, &mut batches);
        let paths: Vec<&str> = sources.iter().map(RelPath::as_str).collect();
        tracing::info!("Change detected: {} - rebuilding", paths.join(", "));
        let started = Instant::now();
        let outcome = tokio::select! {
            () = shutdown.cancelled() => return,
            outcome = apply(&mut builder, &driver, &mut running, &sources) => outcome,
        };
        report(outcome, started.elapsed().as_secs_f32());
    }
}

#[cfg(test)]
mod tests;
