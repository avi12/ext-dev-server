//! Swapping a build into the running browser, holding back what would cut a running job off.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::driver::BrowserDriver;
use crate::error::Result;
use crate::extension::pages::PagePlan;
use crate::extension::refresh::PageRefresh;
use crate::orchestrator::apply::Pass;
use crate::orchestrator::report::Applied;
use crate::orchestrator::{Build, Running};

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
    let is_icon_stale = is_icon_changed && !driver.redraw_icon().await?;
    if is_icon_stale {
        tracing::info!("The background is asleep - the toolbar icon updates on the next reload");
    }
    // Before the pages: a tab reloaded instead of swapped starts the latest build
    let rerun_files = std::mem::take(&mut refresh.rerun_files);
    driver.intercept_loads(Some(Arc::new(refresh.clone())));
    refresh.rerun_files = rerun_files;
    driver.refresh_pages(&refresh).await
}

/// Holds back what of a swappable build would cut a running job off: the background swap and
/// the updates of the pages the jobs run in. Returns the files and page updates applied now.
fn hold_for_jobs(
    running: &mut Running,
    pass: Pass<'_>,
    plan: PagePlan,
    offscreen: &[String],
) -> (Build, PagePlan) {
    let Pass {
        mut build,
        held_pages,
        ..
    } = pass;
    let (mut now, held) = if pass.is_busy {
        running.jobs.split(plan, offscreen)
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

pub(super) async fn swap_build<D: BrowserDriver>(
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
        .any(|file| {
            let refresh = &pass.build.refresh;
            !refresh.is_extension_page_file(file) && !refresh.is_asset(file)
        });
    let is_asset_change = pass
        .build
        .changed_files
        .iter()
        .filter(|file| !pass.build.removed_files.contains(file))
        .any(|file| pass.build.refresh.is_asset(file));
    let offscreen = if pass.is_busy {
        driver.offscreen_documents().await.unwrap_or_else(|error| {
            tracing::warn!("the offscreen documents could not be listed: {error}");
            Vec::new()
        })
    } else {
        Vec::new()
    };
    let (build, plan) = hold_for_jobs(running, pass, plan, &offscreen);
    plan.announce();
    driver.publish_build().await?;
    if is_asset_change {
        if let Err(error) = driver.forget_cached_files(&build.refresh).await {
            tracing::warn!("open pages may show the cached copy of a changed file: {error}");
        }
    }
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

pub(super) async fn swap_new_pages<D: BrowserDriver>(driver: &D, refresh: &PageRefresh) {
    match driver.refresh_pages(refresh).await {
        Ok(0) => {}
        Ok(pages) => tracing::info!("Hot swapped {pages} newly loaded page(s)"),
        Err(error) => tracing::warn!("Looking for newly loaded pages failed: {error}"),
    }
}
