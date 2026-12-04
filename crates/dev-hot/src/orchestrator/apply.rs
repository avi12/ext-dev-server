//! Applying a build to the browser: a swap, a reload when part of it can't be swapped, or a hold
//! while one of the extension's jobs runs.

use std::collections::BTreeSet;

use tokio::time::Instant;

use crate::continuity::jobs::JobSettings;
use crate::driver::BrowserDriver;
use crate::error::Result;
use crate::extension::manifest_change::newly_named;
use crate::extension::pages::PageUpdate;
use crate::extension::refresh::{PageRefresh, MANIFEST_FILE};
use crate::orchestrator::overlay::forget_own_files;
use crate::orchestrator::report::{report, Applied};
use crate::orchestrator::swap::{swap_build, swap_ran_files};
use crate::orchestrator::{Build, Builder, Running};
use crate::types::RelPath;

/// Whether one of the extension's jobs runs. When the project names its jobs, a probe that fails
/// counts as one, since applying a change would cut off a job it couldn't see; the longest hold
/// still ends the wait.
async fn is_busy<D: BrowserDriver>(driver: &D, jobs: &JobSettings) -> bool {
    let Some(probe) = jobs.probe(driver.built_in_job_check()) else {
        return false;
    };
    driver.is_busy(&probe).await.unwrap_or_else(|error| {
        let is_held = jobs.busy_when.is_some();
        if is_held {
            tracing::warn!("Asking whether a job runs failed, so changes stay held: {error}");
        } else {
            tracing::debug!("asking whether a job runs failed: {error}");
        }
        is_held
    })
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

/// `refresh` knowing which of its files are registered user scripts, so they are swapped.
async fn with_user_scripts<D: BrowserDriver>(driver: &D, mut refresh: PageRefresh) -> PageRefresh {
    if !refresh.is_user_scripts_permitted() {
        return refresh;
    }
    match driver.user_script_files().await {
        Ok(files) => refresh.user_script_files = files.into_iter().collect(),
        Err(error) => tracing::warn!("the user scripts could not be read: {error}"),
    }
    refresh
}

pub(super) async fn apply<B: Builder, D: BrowserDriver>(
    builder: &mut B,
    driver: &D,
    running: &mut Running,
    sources: &[RelPath],
) -> Result<Applied> {
    let mut build = builder.build().await?;
    forget_own_files(&mut build);
    if build.changed_files.is_empty() {
        return Ok(Applied::Nothing);
    }
    if build.refresh.is_theme {
        driver.repaint_theme(&build.refresh).await?;
        running.manifest_stamp = build.refresh.manifest_stamp;
        return Ok(Applied::Repainted);
    }
    let (refresh, is_busy) = tokio::join!(
        async { with_user_scripts(driver, with_registered(driver, build.refresh).await).await },
        is_busy(driver, &running.jobs)
    );
    build.refresh = refresh;
    if let Err(error) = build.refresh.carry_lazy_imports().await {
        tracing::warn!("open pages keep the modules their content scripts imported: {error}");
    }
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
pub(super) struct Pass<'sources> {
    pub(super) build: Build,
    /// The edits it was built from.
    pub(super) sources: &'sources [RelPath],
    /// Whether a job runs, so what would cut it off is held instead.
    pub(super) is_busy: bool,
    /// Page updates held back before, applied with this build.
    pub(super) held_pages: Vec<PageUpdate>,
}

/// Whether the running extension took the build's manifest without a reload.
async fn is_manifest_applied<D: BrowserDriver>(
    driver: &D,
    running: &mut Running,
    refresh: &PageRefresh,
) -> bool {
    match driver.apply_manifest(&running.manifest, refresh).await {
        Ok(false) => false,
        Ok(true) => {
            tracing::info!("Applied the manifest changes to the running extension");
            running.manifest_stamp = refresh.manifest_stamp;
            running.manifest.clone_from(&refresh.manifest);
            true
        }
        Err(error) => {
            tracing::warn!("The manifest changes could not be applied in place: {error}");
            false
        }
    }
}

/// The manifest's `storage.managed_schema` file, which the browser reads as it loads the
/// extension to filter the policies set for it.
fn managed_schema(refresh: &PageRefresh) -> Option<&str> {
    let file = refresh.manifest.get("storage")?.get("managed_schema")?;
    Some(file.as_str()?.trim_start_matches('/'))
}

/// Whether no policy reaches the extension, so nothing reads the schema until one is set.
async fn is_without_policy<D: BrowserDriver>(driver: &D) -> bool {
    let probe = "(async () => Object.keys(await chrome.storage.managed.get()).length === 0)()";
    match driver.evaluate_in_background(probe).await {
        Ok(answer) => answer.and_then(|value| value.as_bool()).unwrap_or(false),
        Err(error) => {
            tracing::debug!("asking for the managed storage failed: {error}");
            false
        }
    }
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
    let reload_cause = |loaded_stamp: u64, applied: &BTreeSet<String>| {
        changed_files
            .iter()
            .filter(|file| !removed_files.contains(file) && !applied.contains(*file))
            .find(|file| {
                // A browser that reads anything again takes every file but the manifest
                let is_reread = driver.is_reloadable_in_place() && *file != MANIFEST_FILE;
                !is_reread && !refresh.is_swappable(file, is_extension_reachable, loaded_stamp)
            })
    };
    // The manifest first, where nothing else calls for a reload anyway
    let mut applied = BTreeSet::new();
    let is_manifest_changed = refresh.manifest_stamp != running.manifest_stamp;
    let is_manifest_due = is_manifest_changed && !pass.is_busy;
    if is_manifest_due {
        let named = newly_named(&running.manifest, &refresh.manifest);
        let is_rest_swappable = reload_cause(refresh.manifest_stamp, &named).is_none();
        let is_applied = is_rest_swappable && is_manifest_applied(driver, running, refresh).await;
        if is_applied {
            applied = named;
        }
    }
    if let Some(schema) = managed_schema(refresh) {
        let is_schema_changed = changed_files.iter().any(|file| file == schema);
        let is_unread = is_schema_changed
            && !driver.is_reloadable_in_place()
            && is_without_policy(driver).await;
        if is_unread {
            tracing::info!(
                "No policy is set for the extension, so {schema} waits for its next reload"
            );
            applied.insert(schema.to_owned());
        }
    }
    let cause = reload_cause(running.manifest_stamp, &applied).cloned();
    let Some(cause) = cause else {
        let mut pass = pass;
        // The browser took these in with the manifest; swapping them too would run them twice
        pass.build
            .changed_files
            .retain(|file| !applied.contains(file));
        return swap_build(driver, running, pass).await;
    };
    if pass.is_busy {
        running.hold(refresh).files(changed_files, removed_files);
        return Ok(Applied::Held { cause });
    }
    let reloaded = refresh.for_reload(changed_files, driver.is_reload_restarting_scripts());
    driver.intercept_loads(None);
    running.overlay.retire(driver, refresh).await;
    running.pages.follow(&reloaded, true).await;
    let started = driver.reload_extension(&reloaded).await?;
    running.manifest_stamp = reloaded.manifest_stamp;
    running.manifest.clone_from(&reloaded.manifest);
    running.swapped = None;
    // Open documents also hold copies of the scripts the extension ran in them by file, which no
    // reload replaces
    let written = changed_files
        .iter()
        .filter(|file| !removed_files.contains(file));
    let ran = swap_ran_files(driver, &reloaded, written).await;
    // The reload orphans the open pages' isolated scripts, which can't be revived
    let pages = ran + started + driver.refresh_pages(&reloaded.without_isolated()).await?;
    Ok(Applied::Reloaded { cause, pages })
}

/// Applies the held changes once the jobs end, or once they were held for as long as the project
/// allows.
pub(super) async fn release_held<D: BrowserDriver>(driver: &D, running: &mut Running) {
    let Some(since) = running.held.as_ref().map(|held| held.since) else {
        return;
    };
    let is_overdue = since.elapsed() >= running.jobs.max_hold;
    let is_still_held = !is_overdue && is_busy(driver, &running.jobs).await;
    if is_still_held {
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
