//! The one loop: a batch of saves, then a build, then the changed files swapped into the running
//! browser. The extension is reloaded only for a manifest change it reads at load. Strictly one build
//! at a time: saves landing during a build queue up and are merged into a single follow-up run.
//! While one of the extension's long jobs runs, what would cut it off is held (`held.rs`) and
//! applied the moment the jobs end; the loop then asks whether they did, and only then.

mod held;

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::{interval, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use self::held::Held;
use crate::changes::watcher::ChangeBatch;
use crate::driver::BrowserDriver;
use crate::error::Result;
use crate::jobs::JobSettings;
use crate::pages::{PagePlan, PageSettings, PageSwapper, PageUpdate};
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
    Held {
        cause: String,
    },
}

/// What the browser runs: the manifest the extension was loaded with, and the build swapped in
/// since, which whatever starts from now on is handed.
struct Running {
    manifest_stamp: u64,
    swapped: Option<Arc<PageRefresh>>,
    pages: PageSwapper,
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

/// Whether one of the extension's jobs runs; a probe that fails counts as none.
async fn is_busy<D: BrowserDriver>(driver: &D, jobs: &JobSettings) -> bool {
    let Some(probe) = jobs.probe() else {
        return false;
    };
    driver.is_busy(&probe).await.unwrap_or_else(|error| {
        tracing::warn!("Asking whether a job runs failed: {error}");
        false
    })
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
    let mut build = builder.build().await?;
    if build.changed_files.is_empty() {
        return Ok(Applied::Nothing);
    }
    if build.refresh.is_theme {
        driver.repaint_theme(&build.refresh).await?;
        running.manifest_stamp = build.refresh.manifest_stamp;
        return Ok(Applied::Repainted);
    }
    build.refresh = with_registered(driver, build.refresh).await;
    let is_busy = is_busy(driver, &running.jobs).await;
    let mut pass = Pass {
        build,
        sources,
        is_busy,
        held_pages: Vec::new(),
    };
    if is_busy {
        if let Some(held) = &mut running.held {
            held.follow(&pass.build.refresh);
        }
        return apply_build(driver, running, pass).await;
    }
    if let Some(held) = running.held.take() {
        tracing::info!("The jobs ended - applying the held changes with this build");
        (pass.build, pass.held_pages) = held.merged_into(pass.build);
    }
    apply_build(driver, running, pass).await
}

/// One build to apply to the browser.
struct Pass<'sources> {
    build: Build,
    /// The edits it was built from.
    sources: &'sources [RelPath],
    /// Whether a job runs, so what would cut it off is held instead.
    is_busy: bool,
    /// Page updates held back before, applied with this build.
    held_pages: Vec<PageUpdate>,
}

/// Applies a build to the browser: a swap, or a reload when part of it can't be swapped.
async fn apply_build<D: BrowserDriver>(
    driver: &D,
    running: &mut Running,
    pass: Pass<'_>,
) -> Result<Applied> {
    let is_extension_reachable = driver.is_extension_reachable();
    let Build {
        changed_files,
        removed_files,
        refresh,
    } = &pass.build;
    let cause = changed_files
        .iter()
        .filter(|file| !removed_files.contains(file))
        .find(|file| !refresh.is_swappable(file, is_extension_reachable, running.manifest_stamp))
        .cloned();
    let Some(cause) = cause else {
        return swap_build(driver, running, pass).await;
    };
    if pass.is_busy {
        running.hold(refresh).files(changed_files, removed_files);
        return Ok(Applied::Held { cause });
    }
    driver.intercept_loads(None);
    running.pages.follow(refresh, true).await;
    driver.reload_extension(refresh).await?;
    running.manifest_stamp = refresh.manifest_stamp;
    running.swapped = None;
    // The reload orphans the open pages' isolated scripts, which can't be revived
    let pages = driver
        .refresh_pages(&pass.build.refresh.without_isolated())
        .await?;
    Ok(Applied::Reloaded { cause, pages })
}

/// Holds back what of a swappable build would cut a running job off: the background swap and
/// the updates of the pages the jobs run in. Returns the files and page updates applied now.
fn hold_for_jobs(running: &mut Running, pass: Pass<'_>, plan: PagePlan) -> (Build, PagePlan) {
    let Pass {
        mut build,
        held_pages,
        ..
    } = pass;
    let (mut now, held) = if pass.is_busy {
        running.jobs.split(plan)
    } else {
        (plan, Vec::new())
    };
    for page in &held {
        tracing::info!("A job is running - {} waits until it ends", page.file);
    }
    if !held.is_empty() {
        running.hold(&build.refresh).pages(held);
    }
    let held_background = build
        .refresh
        .background
        .as_ref()
        .filter(|background| pass.is_busy && build.changed_files.contains(&background.file))
        .map(|background| background.file.clone());
    if let Some(background) = held_background {
        tracing::info!("A job is running - the background swap waits until it ends");
        running.hold(&build.refresh).files([&background], []);
        build.changed_files.retain(|file| *file != background);
    }
    let mut updates = held_pages;
    for update in now.updates {
        updates.retain(|held| held.file != update.file);
        updates.push(update);
    }
    now.updates = updates;
    (build, now)
}

async fn swap_build<D: BrowserDriver>(
    driver: &D,
    running: &mut Running,
    pass: Pass<'_>,
) -> Result<Applied> {
    let changed: BTreeSet<&str> = pass
        .build
        .changed_files
        .iter()
        .map(String::as_str)
        .collect();
    let plan = running
        .pages
        .plan(&pass.build.refresh, &changed, pass.sources)
        .await;
    let is_content_change = pass
        .build
        .changed_files
        .iter()
        .filter(|file| !pass.build.removed_files.contains(file))
        .any(|file| !pass.build.refresh.is_extension_page_file(file));
    let (build, plan) = hold_for_jobs(running, pass, plan);
    let mut pages = 0;
    if is_content_change {
        let refresh_for_polling = (!driver.is_load_intercepted()).then(|| build.refresh.clone());
        pages = swap(driver, build.refresh, &build.changed_files).await?;
        running.swapped = refresh_for_polling.map(Arc::new);
    }
    let extension_pages = if plan.is_empty() {
        0
    } else {
        driver.refresh_extension_pages(&plan).await?
    };
    Ok(Applied::Swapped {
        pages,
        extension_pages,
    })
}

/// Applies the held changes once the jobs end, or once they were held for as long as the project
/// allows.
async fn release_held<D: BrowserDriver>(driver: &D, running: &mut Running) {
    let Some(since) = running.held.as_ref().map(|held| held.since) else {
        return;
    };
    let is_overdue = since.elapsed() >= running.jobs.max_hold;
    if !is_overdue && is_busy(driver, &running.jobs).await {
        return;
    }
    let Some(held) = running.held.take() else {
        return;
    };
    if is_overdue {
        tracing::warn!("A job outran the longest hold - applying the held changes anyway");
    } else {
        tracing::info!("The jobs ended - applying the held changes");
    }
    let started = Instant::now();
    let (build, held_pages) = held.into_build();
    let pass = Pass {
        build,
        sources: &[],
        is_busy: false,
        held_pages,
    };
    let outcome = apply_build(driver, running, pass).await;
    report(outcome, started.elapsed().as_secs_f32());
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
        Ok(Applied::Held { cause }) => tracing::info!(
            "{cause} can't be hot swapped and a job is running - the extension reloads once it ends ({seconds:.1}s)"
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
        swapped: None,
        pages,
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
