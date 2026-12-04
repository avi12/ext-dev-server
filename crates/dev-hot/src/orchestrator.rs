//! The one loop: a batch of saves, then a build, then the changed files swapped into the running
//! browser. The extension is reloaded only for a manifest change it reads at load. Strictly one build
//! at a time: saves landing during a build queue up and are merged into a single follow-up run.
//! While one of the extension's long jobs runs, what would cut it off is held (`held.rs`) and
//! applied the moment the jobs end; the loop then asks whether they did, and only then.

mod apply;
mod held;
mod overlay;
mod report;
mod swap;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::{interval, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use self::apply::{apply, release_held};
use self::held::Held;
use self::overlay::Overlay;
use self::report::report;
use self::swap::swap_new_pages;
use crate::changes::watcher::ChangeBatch;
use crate::continuity::jobs::JobSettings;
use crate::driver::BrowserDriver;
use crate::error::Result;
use crate::extension::pages::{PageSettings, PageSwapper};
use crate::extension::refresh::PageRefresh;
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

/// What the browser runs: the manifest the extension was loaded with, and the build swapped in
/// since, which whatever starts from now on is handed.
struct Running {
    manifest_stamp: u64,
    /// The manifest the running extension goes by: the loaded one, with what was applied since.
    manifest: Value,
    swapped: Option<Arc<PageRefresh>>,
    pages: PageSwapper,
    overlay: Overlay,
    jobs: JobSettings,
    /// What waits for the extension's jobs to end.
    held: Option<Held>,
}

impl Running {
    /// The held changes, made on the first one from the build `refresh`.
    fn hold(&mut self, refresh: &PageRefresh) -> &mut Held {
        self.held.get_or_insert_with(|| Held::new(refresh.clone()))
    }
}

/// What the browser was launched with.
#[derive(Debug)]
pub struct Loaded {
    /// The build the extension was loaded from.
    pub refresh: PageRefresh,
    /// How the extension's own pages take a rebuild.
    pub pages: PageSettings,
    /// The extension's long-running jobs, which no swap or reload cuts off.
    pub jobs: JobSettings,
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

/// Rebuilds and swaps for every batch of changes until `shutdown` is cancelled, or the watcher
/// stops and nothing is held. A failed build or swap is logged and the next save tries again.
pub async fn run<B: Builder, D: BrowserDriver>(
    mut batches: mpsc::Receiver<ChangeBatch>,
    mut builder: B,
    driver: D,
    loaded: Loaded,
    shutdown: CancellationToken,
) {
    let mut pages = PageSwapper::new(loaded.pages, &loaded.refresh);
    pages.start(&driver, &loaded.refresh).await;
    let mut idle_checks = interval(loaded.jobs.idle_check);
    idle_checks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut running = Running {
        manifest_stamp: loaded.refresh.manifest_stamp,
        manifest: loaded.refresh.manifest.clone(),
        swapped: None,
        pages,
        overlay: Overlay::new(&loaded.refresh),
        jobs: loaded.jobs,
        held: None,
    };
    let mut ticks = interval(NEW_PAGE_POLL_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut is_watching = true;
    loop {
        let batch = tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            batch = batches.recv(), if is_watching => batch,
            _ = idle_checks.tick(), if running.held.is_some() => {
                release_held(&driver, &mut running).await;
                if !is_watching && running.held.is_none() {
                    return;
                }
                continue;
            }
            _ = ticks.tick(), if running.swapped.is_some() && is_watching => {
                if let Some(refresh) = &running.swapped {
                    swap_new_pages(&driver, refresh).await;
                }
                continue;
            }
        };
        let Some(batch) = batch else {
            is_watching = false;
            if running.held.is_none() {
                return;
            }
            continue;
        };
        let sources = merged_paths(batch, &mut batches);
        let paths: Vec<&str> = sources.iter().map(RelPath::as_str).collect();
        tracing::info!("Change detected: {} - rebuilding", paths.join(", "));
        let started = Instant::now();
        let outcome = tokio::select! {
            () = shutdown.cancelled() => return,
            outcome = apply(&mut builder, &driver, &mut running, sources.as_slice()) => outcome,
        };
        report(outcome, started.elapsed().as_secs_f32());
    }
}

#[cfg(test)]
mod tests;
