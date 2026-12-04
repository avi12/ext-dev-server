//! Swapping a build into the running browser, holding back what would cut a running job off.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::driver::BrowserDriver;
use crate::error::Result;
use crate::extension::pages::is_stylesheet;
use crate::extension::pages::PagePlan;
use crate::extension::refresh::PageRefresh;
use crate::orchestrator::apply::Pass;
use crate::orchestrator::report::Applied;
use crate::orchestrator::{Build, Running};

/// Brings what the pages call into up to date: the background and the toolbar icon. Returns the
/// build that pages loading from now on get, and the one the open pages are handed, which also
/// reruns the scripts tied to the old background.
async fn prepare_swap<D: BrowserDriver>(
    driver: &D,
    mut refresh: PageRefresh,
    changed_files: &[String],
) -> Result<(Arc<PageRefresh>, PageRefresh)> {
    let is_extension_reachable = driver.is_extension_reachable();
    let is_background_changed = changed_files
        .iter()
        .any(|file| refresh.is_run_by_background(file, is_extension_reachable));
    if is_background_changed {
        match driver.swap_background(&refresh).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::info!("The background is asleep - it gets the new build when it wakes");
            }
            Err(error) => tracing::warn!("The background was not swapped: {error}"),
        }
        // Scripts that hold on to the old background (a port, say) start again in every page
        let held_on = refresh.swap.rerun_after_background_swap.iter().cloned();
        refresh.rerun_files.extend(held_on);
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
    let reload_files = std::mem::take(&mut refresh.reload_files);
    let settled = Arc::new(refresh.clone());
    driver.intercept_loads(Some(Arc::clone(&settled)));
    refresh.rerun_files = rerun_files;
    refresh.reload_files = reload_files;
    Ok((settled, refresh))
}

/// Hands the open web pages the swap and the open extension pages their `plan` at once, the two
/// never being the same documents; returns how many of each were reached.
async fn update_open_pages<D: BrowserDriver>(
    driver: &D,
    refresh: Option<&PageRefresh>,
    plan: &PagePlan,
) -> Result<(usize, usize)> {
    let web_pages = async {
        let Some(refresh) = refresh else {
            return Ok(0);
        };
        driver.refresh_pages(refresh).await
    };
    let extension_pages = async {
        if plan.is_empty() {
            return Ok(0);
        }
        driver.refresh_extension_pages(plan).await
    };
    let (web_pages, extension_pages) = tokio::join!(web_pages, extension_pages);
    Ok((web_pages?, extension_pages?))
}

/// Hands the browser the rebuilt user scripts among `written`, and the scripts and stylesheets
/// nothing holds, for where the old copies are; returns how many open pages took them.
pub(super) async fn swap_ran_files<'file, D: BrowserDriver>(
    driver: &D,
    refresh: &PageRefresh,
    written: impl Iterator<Item = &'file String>,
) -> usize {
    let changed: Vec<String> = written
        .filter(|file| {
            let is_loose_sheet = is_stylesheet(file) && refresh.is_asset(file);
            refresh.user_script_files.contains(*file)
                || refresh.is_run_on_request(file)
                || is_loose_sheet
        })
        .cloned()
        .collect();
    if changed.is_empty() {
        return 0;
    }
    match driver.swap_ran_files(refresh, &changed).await {
        Ok(pages) => pages,
        Err(error) => {
            tracing::warn!("open pages keep the files they were given: {error}");
            0
        }
    }
}

/// Holds back what of a swappable build would cut a running job off: the background swap and
/// the updates of the pages the jobs run in. Returns the files and page updates applied now.
fn hold_for_jobs(
    running: &mut Running,
    pass: Pass<'_>,
    plan: PagePlan,
    offscreen: &[String],
    is_extension_reachable: bool,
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
    let (held_background, changed_files): (Vec<String>, Vec<String>) =
        std::mem::take(&mut build.changed_files)
            .into_iter()
            .partition(|file| {
                pass.is_busy
                    && build
                        .refresh
                        .is_run_by_background(file, is_extension_reachable)
            });
    build.changed_files = changed_files;
    if !held_background.is_empty() {
        tracing::info!("A job is running - the background swap waits until it ends");
        running.hold(&build.refresh).files(&held_background, []);
    }
    let mut updates = held_pages;
    for update in now.updates {
        updates.retain(|held| held.file != update.file);
        updates.push(update);
    }
    now.updates = updates;
    (build, now)
}

/// The offscreen documents, which only a running job makes worth listing.
async fn offscreen_while_busy<D: BrowserDriver>(driver: &D, is_busy: bool) -> Vec<String> {
    if !is_busy {
        return Vec::new();
    }
    driver.offscreen_documents().await.unwrap_or_else(|error| {
        tracing::warn!("the offscreen documents could not be listed: {error}");
        Vec::new()
    })
}

/// What a swap that keeps the extension loaded does ahead of applying it.
async fn prepare_in_place<D: BrowserDriver>(driver: &D, build: &mut Build) {
    if let Err(error) = driver.reload_rulesets(&build.changed_files).await {
        tracing::warn!("the rebuilt rulesets wait for the extension's next reload: {error}");
    }
    // A script that can't run twice in a document has its tabs reloaded onto the new copy
    let changed = build.changed_files.iter();
    build.refresh.reload_files = changed
        .filter(|file| build.refresh.is_tab_reloading_script(file))
        .cloned()
        .collect();
}

pub(super) async fn swap_build<D: BrowserDriver>(
    driver: &D,
    running: &mut Running,
    mut pass: Pass<'_>,
) -> Result<Applied> {
    let messages = running
        .overlay
        .messages(&mut pass.build, driver.is_reloadable_in_place());
    let changed: BTreeSet<&str> = pass
        .build
        .changed_files
        .iter()
        .map(String::as_str)
        .collect();
    let mut plan = running
        .pages
        .plan(&pass.build.refresh, &changed, pass.sources)
        .await;
    // Swapped stylesheets are followed by the adopted ones that resolve their messages
    if let Some(override_of_i18n) = &pass.build.refresh.message_override {
        plan.append_to_style_swaps(override_of_i18n);
    }
    if let Some(messages) = &messages {
        let expression = messages.page_expression();
        running
            .pages
            .include_every_page(&mut plan, &pass.build.refresh, expression);
    }
    let written = || {
        let build = &pass.build;
        let files = build.changed_files.iter();
        files.filter(|file| !build.removed_files.contains(file))
    };
    let is_content_change = written().any(|file| {
        let refresh = &pass.build.refresh;
        // A module a page shares with the background is both
        let is_page_alone = refresh.is_extension_page_file(file) && !refresh.is_background(file);
        !is_page_alone && !refresh.is_asset(file)
    });
    let is_asset_change = written().any(|file| pass.build.refresh.is_asset(file));
    let offscreen = offscreen_while_busy(driver, pass.is_busy).await;
    let (build, plan) = hold_for_jobs(
        running,
        pass,
        plan,
        &offscreen,
        driver.is_extension_reachable(),
    );
    plan.announce();
    driver.publish_build().await?;
    let mut build = build;
    let is_reloadable = driver.is_reloadable_in_place();
    // A document loaded from now on is to read a rebuilt lazy module off disk too
    let is_lazy_change = build
        .changed_files
        .iter()
        .any(|file| build.refresh.lazy_files().any(|lazy| lazy == file));
    let is_forgetting = is_asset_change || is_lazy_change || is_reloadable;
    if is_forgetting {
        if let Err(error) = driver.forget_cached_files(&build.refresh).await {
            tracing::warn!("open pages may show the cached copy of a changed file: {error}");
        }
    }
    if is_reloadable {
        prepare_in_place(driver, &mut build).await;
    }
    let is_applied = running
        .overlay
        .apply(driver, &build.refresh, messages.as_ref(), is_reloadable)
        .await;
    if !is_applied {
        // The browser reads the rulesets itself as it loads, which says what is wrong with them
        driver.reload_extension(&build.refresh).await?;
    }
    let written = build
        .changed_files
        .iter()
        .filter(|file| !build.removed_files.contains(file));
    let ran_file_pages = swap_ran_files(driver, &build.refresh, written).await;
    // What the pages call into comes before any page
    let prepared = if is_content_change {
        Some(prepare_swap(driver, build.refresh, &build.changed_files).await?)
    } else {
        None
    };
    let open = prepared.as_ref().map(|(_settled, open)| open);
    let (pages, extension_pages) = update_open_pages(driver, open, &plan).await?;
    let polled = prepared.filter(|_prepared| !driver.is_load_intercepted());
    if let Some((settled, _open)) = polled {
        running.swapped = Some(settled);
    }
    Ok(Applied::Swapped {
        pages: pages + ran_file_pages,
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
