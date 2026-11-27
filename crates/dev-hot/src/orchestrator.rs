//! The one loop: a batch of saves, then a build, then the changed files swapped into the running
//! browser. The extension is reloaded only for a manifest change it reads at load. Strictly one build
//! at a time: saves landing during a build queue up and are merged into a single follow-up run.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::{interval, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::changes::watcher::ChangeBatch;
use crate::driver::BrowserDriver;
use crate::error::Result;
use crate::refresh::PageRefresh;

/// How often a driver that can't intercept loads looks for pages loaded since a swap.
const NEW_PAGE_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// What one build left in the directory the browser loaded the extension from.
#[derive(Debug)]
pub struct Build {
    /// The output files that differ from the build before, as the manifest names them.
    pub changed_files: Vec<String>,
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
    Swapped { pages: usize },
    Reloaded { cause: String, pages: usize },
}

/// What the browser runs: the manifest the extension was loaded with, and the build swapped in
/// since, which whatever starts from now on is handed.
struct Running {
    manifest_stamp: u64,
    swapped: Option<Arc<PageRefresh>>,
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

async fn apply<B: Builder, D: BrowserDriver>(
    builder: &mut B,
    driver: &D,
    running: &mut Running,
) -> Result<Applied> {
    let Build {
        changed_files,
        refresh,
    } = builder.build().await?;
    if changed_files.is_empty() {
        return Ok(Applied::Nothing);
    }
    let is_extension_reachable = driver.is_extension_reachable();
    let cause = changed_files
        .iter()
        .find(|file| !refresh.is_swappable(file, is_extension_reachable, running.manifest_stamp));
    let Some(cause) = cause.cloned() else {
        let refresh_for_polling = (!driver.is_load_intercepted()).then(|| refresh.clone());
        let pages = swap(driver, refresh, &changed_files).await?;
        running.swapped = refresh_for_polling.map(Arc::new);
        return Ok(Applied::Swapped { pages });
    };
    driver.intercept_loads(None);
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
        Ok(Applied::Swapped { pages }) => {
            tracing::info!("Hot swapped, {pages} open page(s) included ({seconds:.1}s)");
        }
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
fn merged_paths(batch: ChangeBatch, batches: &mut mpsc::Receiver<ChangeBatch>) -> String {
    let queued = std::iter::from_fn(|| batches.try_recv().ok());
    let paths: Vec<String> = std::iter::once(batch)
        .chain(queued)
        .flat_map(|batch| batch.events)
        .map(|event| event.path.as_str().to_owned())
        .collect();
    paths.join(", ")
}

/// Rebuilds and swaps for every batch of changes until `shutdown` is cancelled or the watcher
/// stops. `manifest_stamp` is the loaded manifest's. A failed build or swap is logged and the next
/// save tries again.
pub async fn run<B: Builder, D: BrowserDriver>(
    mut batches: mpsc::Receiver<ChangeBatch>,
    mut builder: B,
    driver: D,
    manifest_stamp: u64,
    shutdown: CancellationToken,
) {
    let mut running = Running {
        manifest_stamp,
        swapped: None,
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
        let paths = merged_paths(batch, &mut batches);
        tracing::info!("Change detected: {paths} - rebuilding");
        let started = Instant::now();
        let outcome = tokio::select! {
            () = shutdown.cancelled() => return,
            outcome = apply(&mut builder, &driver, &mut running) => outcome,
        };
        report(outcome, started.elapsed().as_secs_f32());
    }
}

#[cfg(test)]
mod tests;
