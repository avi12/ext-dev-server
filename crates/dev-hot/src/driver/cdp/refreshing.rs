//! One target's share of a refresh; a closed, vanished or silent one never fails the batch.

use tokio::time::timeout;

use crate::driver::cdp::access::target::{CdpTarget, TargetKind};
use crate::driver::cdp::session::handover::Handover;
use crate::driver::cdp::session::{Host, Session};
use crate::driver::PAGE_REFRESH_TIMEOUT;
use crate::extension::pages::PagePlan;

/// A tab running a rebuilt script that is never swapped is reloaded instead.
pub(super) async fn refresh_target(
    target: CdpTarget,
    handover: Handover<'_>,
    extension_name: &str,
) -> bool {
    let Some(url) = target.debugger_url() else {
        return false;
    };
    let is_tab = matches!(target.kind, TargetKind::Page);
    let is_reloaded = is_tab && handover.refresh.is_reloaded_on(&target.url);
    let handover = Handover {
        is_top_target: is_tab,
        ..handover
    };
    let refreshing = async {
        if is_reloaded {
            return Session::reload(url).await.map(|()| true);
        }
        Session::refresh(url, handover, extension_name).await
    };
    match timeout(PAGE_REFRESH_TIMEOUT, refreshing).await {
        Ok(Ok(is_reached)) => is_reached,
        Ok(Err(error)) => {
            tracing::warn!("CDP refresh of {} skipped: {error}", target.id);
            false
        }
        Err(_elapsed) => false,
    }
}

/// Has one target's documents read their files again.
pub(super) async fn forget_cached_files(target: CdpTarget) {
    let Some(url) = target.debugger_url() else {
        return;
    };
    let forgetting = Session::forget_cached_files(url);
    match timeout(PAGE_REFRESH_TIMEOUT, forgetting).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!("{} keeps its cached files: {error}", target.id),
        Err(_elapsed) => tracing::warn!("{} stopped answering", target.id),
    }
}

/// How many of an extension page's parts of `plan` were handed to it.
pub(super) async fn update_extension_target(
    target: &CdpTarget,
    plan: &PagePlan,
    origin: &str,
    devtools: &[String],
) -> usize {
    let Some(url) = target.debugger_url() else {
        return 0;
    };
    let is_frame_target = target.kind == TargetKind::Iframe;
    let host = if is_frame_target {
        Host::Frame { devtools }
    } else {
        Host::Tab
    };
    let updating = Session::update_extension_pages(url, plan, origin, host);
    match timeout(PAGE_REFRESH_TIMEOUT, updating).await {
        Ok(Ok(updated)) => updated,
        Ok(Err(error)) => {
            tracing::warn!(
                "CDP update of extension page {} skipped: {error}",
                target.id
            );
            0
        }
        Err(_elapsed) => 0,
    }
}
