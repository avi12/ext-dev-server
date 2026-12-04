//! Brings every open frame in line with the content scripts the loaded build and the extension's
//! host access call for, the way the browser decides it for a new document (`content_scripts`).
//! The browser itself never touches a document that is already open: a reload leaves its content
//! scripts cut off, and host access granted later reaches only new documents. So:
//!
//! - A frame that should run isolated scripts but has no world that reaches the extension gets a
//!   relayed one (`relay`), after its cut-off copies are shut down; a frame that never ran the
//!   extension also gets its MAIN-world scripts.
//! - A frame whose host access is gone has its scripts stopped, in both worlds.
//!
//! The stylesheets the browser injected can't be removed (they have no key and the protocol can't
//! edit them), so a stopped frame keeps them until it reloads.

mod foreign;
mod frame;
mod loading;
mod state;
mod teardown;
mod worlds;

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use serde_json::Value;
use tokio::sync::OnceCell;
use tokio::time::timeout;

use self::frame::{restart_relay, retire_relay, start_frame, stop_frame};
use self::loading::{after_loading, Loading};
use self::state::{extension_state, merge_registered, ExtensionState};
pub(super) use self::teardown::tear_down;
use self::worlds::sort_worlds;
use crate::driver::cdp::access::http;
use crate::driver::cdp::access::target::{CdpTarget, TargetKind};
use crate::driver::cdp::session::frames::FrameWorlds;
use crate::driver::cdp::session::Session;
use crate::driver::cdp::supervisor::{relay, Shared};
use crate::error::{Error, Result};
use crate::extension::content_scripts::{FrameUrl, HostAccess};
use crate::extension::refresh::{FrameScripts, PageRefresh};

const TARGETS_PATH: &str = "/json/list";
/// How long bringing every open frame in line may take, so a page or background that stops
/// answering never holds up the next turn.
const RECONCILE_TIMEOUT: Duration = Duration::from_secs(60);

/// What one frame needs.
type Wanted<'refresh> = FrameScripts<'refresh>;

fn wanted<'refresh>(
    loaded: &'refresh PageRefresh,
    frame: &FrameWorlds,
    access: &HostAccess,
) -> Wanted<'refresh> {
    let url = FrameUrl {
        url: &frame.url,
        parent_url: frame.parent_url.as_deref(),
        is_top: frame.is_top,
    };
    loaded.frame_scripts(url, Some(access))
}

/// One tab being brought in line: its session on the browser-wide connection, and what it should run.
#[derive(Clone, Copy)]
struct Tab<'tab> {
    session: &'tab str,
    loaded: &'tab PageRefresh,
    access: &'tab HostAccess,
    /// Whether the extension has just reloaded, so a relayed world runs an earlier build.
    is_after_reload: bool,
    /// The build's messages, by locale, and the locale the browser chose.
    locales: &'tab Value,
    locale: Option<&'tab str>,
    /// The frames left to be relayed once their documents have loaded.
    loading: &'tab Loading,
    /// The other dev servers running, listed once a pass meets another extension's relayed world.
    other_servers: &'tab OnceCell<Vec<u32>>,
}

impl Tab<'_> {
    /// The browser's id of the tab, when it can be told.
    async fn tab_id(&self, shared: &Shared) -> Option<i64> {
        relay::tab_of(shared, self.session).await
    }
}

/// Brings one frame in line; tells whether anything changed.
async fn sync_frame(
    shared: &Shared,
    tab: &Tab<'_>,
    inspector: &mut Session,
    frame: &FrameWorlds,
) -> Result<bool> {
    // A frame in another process belongs to a target of its own
    let Some(page) = frame.page else {
        return Ok(false);
    };
    let wanted = wanted(tab.loaded, frame, tab.access);
    let worlds = sort_worlds(shared, tab.session, frame, page);
    let is_served = !worlds.live.is_empty() || worlds.relay.is_some();
    match (wanted.isolated.is_empty(), is_served) {
        (true, true) => stop_frame(shared, tab, inspector, &worlds)
            .await
            .map(|()| true),
        (false, false) => {
            // A loading document may yet get the browser's own copy of the scripts
            let is_relayed_now = worlds.stopped_linked.is_empty();
            let is_waiting = is_relayed_now && inspector.is_loading(page).await?;
            if is_waiting {
                tab.loading.wait_for(tab.session, page);
                return Ok(false);
            }
            start_frame(shared, tab, inspector, &worlds, &wanted)
                .await
                .map(|()| true)
        }
        (false, true) if !worlds.live.is_empty() => {
            // The browser ran its own copy in a frame that was relayed while it loaded
            let Some(relay) = worlds.relay.as_ref() else {
                return Ok(false);
            };
            retire_relay(shared, tab, inspector, relay)
                .await
                .map(|()| true)
        }
        (false, true) => {
            let Some(relay) = worlds.relay.as_ref().filter(|_| tab.is_after_reload) else {
                return Ok(false);
            };
            restart_relay(shared, tab, inspector, relay, &wanted)
                .await
                .map(|()| true)
        }
        (true, false) => Ok(false),
    }
}

async fn sync_target(shared: &Shared, tab: Tab<'_>, target: &CdpTarget) -> Result<usize> {
    let url = target
        .debugger_url()
        .ok_or(Error::Protocol("a target has no socket".to_owned()))?;
    let mut inspector = Session::open(url).await?;
    let mut changed = 0;
    let outcome = async {
        let extension = &shared.extension;
        let mut frames = inspector
            .frame_worlds(&extension.name, &extension.origin)
            .await?;
        // The root of a cross-site frame's own target is no tab's top frame
        let is_frame_target = target.kind == TargetKind::Iframe;
        if is_frame_target {
            for frame in &mut frames {
                frame.is_top = false;
            }
        }
        let retired =
            foreign::retire_left_behind(&mut inspector, &frames, tab.other_servers).await?;
        let is_any_retired = retired > 0;
        if is_any_retired {
            tracing::info!("retired {retired} relayed world(s) a stopped dev server left for another extension");
        }
        for frame in &frames {
            changed += usize::from(sync_frame(shared, &tab, &mut inspector, frame).await?);
        }
        Ok::<_, Error>(())
    }
    .await;
    inspector.close().await;
    outcome.map(|()| changed)
}

/// Warns of each tab that failed and is still where it was; one that closed or moved on meanwhile
/// gets its scripts as its new document starts.
async fn report_left(shared: &Shared, failed: Vec<(&CdpTarget, Error)>) {
    if failed.is_empty() {
        return;
    }
    let open = open_targets(shared).await.unwrap_or_default();
    for (target, error) in failed {
        let found = open.iter().find(|now| now.id == target.id);
        let is_still_there = found.is_some_and(|now| now.url == target.url);
        if is_still_there {
            tracing::warn!("a tab was left as it was ({}): {error}", target.url);
        } else {
            tracing::debug!("a tab closed or moved on while it was synced: {error}");
        }
    }
}

async fn open_targets(shared: &Shared) -> Result<Vec<CdpTarget>> {
    let list = http::get(&shared.endpoint, TARGETS_PATH).await?;
    Ok(serde_json::from_str(&list)?)
}

/// Syncs the tab of `session`, handing both back so a busy one can be tried again.
async fn sync_open_tab<'target>(
    shared: &Shared,
    any_tab: Tab<'_>,
    session: String,
    target: &'target CdpTarget,
) -> (String, &'target CdpTarget, Result<usize>) {
    let tab = Tab {
        session: &session,
        ..any_tab
    };
    let outcome = sync_target(shared, tab, target).await;
    (session, target, outcome)
}

async fn reconcile(
    shared: &Shared,
    reloading: Option<&PageRefresh>,
    loading: &Loading,
) -> Result<usize> {
    let ExtensionState {
        access,
        registered,
        locale,
    } = extension_state(shared).await;
    // What a frame starts is the build that runs now, the swapped one once there is one
    let loaded = merge_registered(shared, registered)?;
    let documents = {
        let mut state = shared.state();
        state.access = access.clone();
        state.documents.clone()
    };
    let targets = open_targets(shared).await?;
    let open: Vec<(String, &CdpTarget)> = documents
        .into_iter()
        .filter_map(|(session, target_id)| {
            let target = targets.iter().find(|target| target.id.0 == target_id)?;
            let is_reloading = reloading.is_some_and(|refresh| refresh.is_reloaded_on(&target.url));
            let is_open = target.debugger_url().is_some() && !is_reloading;
            is_open.then_some((session, target))
        })
        .collect();
    let locales = loaded.locales();
    let other_servers = OnceCell::new();
    // Each open tab is this one with its own session
    let any_tab = Tab {
        session: "",
        loaded: &loaded,
        access: &access,
        is_after_reload: reloading.is_some(),
        locales,
        locale: locale.as_deref(),
        loading,
        other_servers: &other_servers,
    };
    // Every tab at once, each over a session of its own
    let sync = |(session, target)| sync_open_tab(shared, any_tab, session, target);
    let mut changed = 0;
    // A tab still loading can be too busy to answer, so the ones that failed get a second turn
    // once the rest are done
    let mut busy = Vec::new();
    for (session, target, outcome) in join_all(open.into_iter().map(sync)).await {
        match outcome {
            Ok(count) => changed += count,
            Err(_) => busy.push((session, target)),
        }
    }
    let mut failed = Vec::new();
    for (_session, target, outcome) in join_all(busy.into_iter().map(sync)).await {
        match outcome {
            Ok(count) => changed += count,
            Err(error) => failed.push((target, error)),
        }
    }
    report_left(shared, failed).await;
    Ok(changed)
}

/// Brings every open frame in line, `reason` naming why for the log. The tabs `reloading` is
/// about to reload are left to their new documents.
pub(super) async fn run(
    shared: Arc<Shared>,
    reason: &'static str,
    reloading: Option<Arc<PageRefresh>>,
) {
    let _one_at_a_time = shared.reconciling.lock().await;
    let loading = Loading::default();
    let pass = reconcile(&shared, reloading.as_deref(), &loading);
    let outcome = timeout(RECONCILE_TIMEOUT, pass).await;
    after_loading(&shared, &loading);
    let Ok(outcome) = outcome else {
        tracing::warn!(
            "{reason} - open frames were not all brought in line within {}s",
            RECONCILE_TIMEOUT.as_secs()
        );
        return;
    };
    match outcome {
        Ok(0) => {}
        Ok(changed) => tracing::info!(
            "{reason} - brought {changed} open frame(s) in line with the content scripts"
        ),
        Err(error) => tracing::warn!("{reason} - open frames were left as they were: {error}"),
    }
}
