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

use std::path::Path;
use std::sync::Arc;

use serde_json::json;

use super::protocol::{CreatedWorld, EvaluationReply};
use super::relay::{self, PAGE_BINDING};
use super::{Relay, Shared};
use crate::content_scripts::{ContentScriptEntry, FrameUrl, HostAccess, World};
use crate::driver::cdp::http;
use crate::driver::cdp::session::frames::{FrameWorlds, WorldKind};
use crate::driver::cdp::session::tracking::isolated_ledger;
use crate::driver::cdp::session::Session;
use crate::driver::cdp::target::CdpTarget;
use crate::error::{Error, Result};
use crate::refresh::{FrameScripts, PageRefresh};

const TARGETS_PATH: &str = "/json/list";
/// How WXT names a content script's "a newer copy started" event: `<id>:<entrypoint>:<event>`,
/// the id being `undefined` in the page's own world.
const STARTED_EVENT: &str = "wxt:content-script-started";
const PAGE_WORLD_ID: &str = "undefined";
const STOP_MESSAGE_ID: &str = "dev-server";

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

/// Tells each of `files` a newer copy of it started, in the world it runs in.
fn stop_expressions<'file>(
    files: impl IntoIterator<Item = &'file str>,
    world_id: &str,
) -> Vec<String> {
    files
        .into_iter()
        .filter_map(|file| Path::new(file).file_stem()?.to_str())
        .map(|entrypoint| {
            let event = format!("{world_id}:{entrypoint}:{STARTED_EVENT}");
            let detail = json!({ "contentScriptName": entrypoint, "messageId": STOP_MESSAGE_ID });
            format!(
                "document.dispatchEvent(new CustomEvent({}, {{ detail: {detail} }}))",
                json!(event)
            )
        })
        .collect()
}

fn all_scripts(loaded: &PageRefresh, world: World) -> impl Iterator<Item = &str> {
    loaded
        .entries
        .iter()
        .filter(move |entry| entry.world == world)
        .flat_map(|entry| entry.scripts.iter().map(String::as_str))
}

/// Evaluates in one context of a session of the browser-wide connection.
async fn evaluate(shared: &Shared, session: &str, context_id: u64, expression: &str) -> Result<()> {
    let params = json!({ "expression": expression, "contextId": context_id });
    let reply = shared.call(session, "Runtime.evaluate", params).await?;
    let reply: EvaluationReply = serde_json::from_value(reply)?;
    if let Err(thrown) = reply.outcome() {
        tracing::warn!("a relayed content script threw as it started: {thrown}");
    }
    Ok(())
}

/// Makes the frame's relayed world and starts the isolated scripts in it.
async fn start_relayed(
    shared: &Shared,
    session: &str,
    frame: &FrameWorlds,
    loaded: &PageRefresh,
    wanted: &Wanted<'_>,
) -> Result<()> {
    let params = json!({ "frameId": frame.frame_id, "worldName": shared.extension.name });
    let reply = shared
        .call(session, "Page.createIsolatedWorld", params)
        .await?;
    let CreatedWorld {
        execution_context_id: context_id,
    } = serde_json::from_value(reply)?;
    let binding = json!({ "name": PAGE_BINDING, "executionContextId": context_id });
    shared.call(session, "Runtime.addBinding", binding).await?;
    shared.state().relays.push(Relay {
        session: session.to_owned(),
        frame_id: frame.frame_id.clone(),
        context_id,
    });
    let extension = &shared.extension;
    let shim = relay::page_shim(&extension.id, &extension.origin, &loaded.manifest)?;
    evaluate(shared, session, context_id, &shim).await?;
    let ledger = isolated_ledger(Some(&extension.origin), loaded)?;
    evaluate(shared, session, context_id, &ledger).await?;
    // The world shares the document, so its stylesheets apply to the page
    let styles = loaded.style_expression_for(&wanted.style_sheets)?;
    evaluate(shared, session, context_id, &styles).await?;
    for source in wanted
        .isolated
        .iter()
        .filter_map(|file| loaded.script_source(file))
    {
        evaluate(shared, session, context_id, source).await?;
    }
    Ok(())
}

/// One tab being brought in line: its session on the browser-wide connection, and what it should run.
#[derive(Clone, Copy)]
struct Tab<'tab> {
    session: &'tab str,
    loaded: &'tab PageRefresh,
    access: &'tab HostAccess,
}

/// Stops what serves a frame whose host access is gone: its live isolated worlds and its page
/// scripts. Each stopped world is remembered, so it is neither stopped twice nor counted as serving.
async fn stop_frame(
    shared: &Shared,
    tab: &Tab<'_>,
    inspector: &mut Session,
    frame: &Worlds<'_>,
) -> Result<()> {
    let extension_id = shared.extension.id.as_str();
    let isolated_stops = stop_expressions(all_scripts(tab.loaded, World::Isolated), extension_id);
    for &context_id in &frame.live {
        inspector
            .shut_down_world(context_id, &isolated_stops, WorldKind::Linked)
            .await?;
    }
    // A relayed world stays, its link open, so the scripts can start in it again
    if let Some(relay) = &frame.relay {
        inspector
            .shut_down_world(relay.context_id, &isolated_stops, WorldKind::Linked)
            .await?;
        evaluate(
            shared,
            tab.session,
            relay.context_id,
            relay::RESET_EXPRESSION,
        )
        .await?;
    }
    if !frame.is_page_stopped {
        let page_stops = stop_expressions(all_scripts(tab.loaded, World::Main), PAGE_WORLD_ID);
        inspector
            .shut_down_world(frame.page, &page_stops, WorldKind::Page)
            .await?;
    }
    let mut state = shared.state();
    let relayed = frame.relay.as_ref().map(|relay| relay.context_id);
    let stopped = frame
        .live
        .iter()
        .copied()
        .chain(relayed)
        .chain([frame.page]);
    state
        .stopped
        .extend(stopped.map(|context_id| (tab.session.to_owned(), context_id)));
    Ok(())
}

/// Starts the scripts a frame should run: in a world of it that reaches the extension and was only
/// stopped, else in a relayed one, after its cut-off copies are shut down. The page scripts run
/// again where the dev server stopped them, or where the extension never ran.
async fn start_frame(
    shared: &Shared,
    tab: &Tab<'_>,
    inspector: &mut Session,
    frame: &Worlds<'_>,
    wanted: &Wanted<'_>,
) -> Result<()> {
    let loaded = tab.loaded;
    if let Some(&context_id) = frame.stopped_linked.first() {
        let ledger = isolated_ledger(Some(&shared.extension.origin), loaded)?;
        inspector.run_in(context_id, &ledger).await?;
        inspector
            .run_in(
                context_id,
                &loaded.style_expression_for(&wanted.style_sheets)?,
            )
            .await?;
        for source in wanted
            .isolated
            .iter()
            .filter_map(|file| loaded.script_source(file))
        {
            inspector.run_in(context_id, source).await?;
        }
        shared
            .state()
            .stopped
            .remove(&(tab.session.to_owned(), context_id));
    } else {
        let extension_id = shared.extension.id.as_str();
        let isolated_stops = stop_expressions(all_scripts(loaded, World::Isolated), extension_id);
        for &context_id in &frame.cut_off {
            inspector
                .shut_down_world(context_id, &isolated_stops, WorldKind::CutOff)
                .await?;
        }
        shared.state().stopped.extend(
            frame
                .cut_off
                .iter()
                .map(|&context_id| (tab.session.to_owned(), context_id)),
        );
        start_relayed(shared, tab.session, frame.frame, loaded, wanted).await?;
    }
    let is_page_due = frame.is_page_stopped || frame.frame.extension.is_empty();
    if is_page_due {
        for source in wanted
            .page
            .iter()
            .filter_map(|file| loaded.script_source(file))
        {
            inspector.run_in(frame.page, source).await?;
        }
        shared
            .state()
            .stopped
            .remove(&(tab.session.to_owned(), frame.page));
    }
    Ok(())
}

/// One frame's worlds, sorted by what serves it.
struct Worlds<'frame> {
    frame: &'frame FrameWorlds,
    page: u64,
    /// Isolated worlds that reach the extension and run its scripts.
    live: Vec<u64>,
    /// Isolated worlds that reach the extension, whose scripts the dev server stopped.
    stopped_linked: Vec<u64>,
    /// Isolated worlds a reload cut off, not yet shut down.
    cut_off: Vec<u64>,
    relay: Option<Relay>,
    is_page_stopped: bool,
}

fn sort_worlds<'frame>(
    shared: &Shared,
    session: &str,
    worlds: &'frame FrameWorlds,
    page: u64,
) -> Worlds<'frame> {
    let state = shared.state();
    let relay = state
        .relays
        .iter()
        .find(|relay| relay.session == session && relay.frame_id == worlds.frame_id)
        .cloned();
    let is_stopped = |context_id: u64| state.stopped.contains(&(session.to_owned(), context_id));
    let mut sorted = Worlds {
        frame: worlds,
        page,
        live: Vec::new(),
        stopped_linked: Vec::new(),
        cut_off: Vec::new(),
        is_page_stopped: is_stopped(page),
        relay: None,
    };
    for &(context_id, is_linked) in &worlds.extension {
        let is_relay = relay
            .as_ref()
            .is_some_and(|relay| relay.context_id == context_id);
        match (is_relay, is_linked, is_stopped(context_id)) {
            (true, _, false) => sorted.relay.clone_from(&relay),
            (false, false, true) => {}
            (false, true, false) => sorted.live.push(context_id),
            (_, true, true) | (true, false, true) => sorted.stopped_linked.push(context_id),
            (false, false, false) => sorted.cut_off.push(context_id),
        }
    }
    sorted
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
        (false, false) => start_frame(shared, tab, inspector, &worlds, &wanted)
            .await
            .map(|()| true),
        _ => Ok(false),
    }
}

async fn sync_target(
    shared: &Shared,
    session: &str,
    url: &str,
    loaded: &PageRefresh,
    access: &HostAccess,
) -> Result<usize> {
    let tab = Tab {
        session,
        loaded,
        access,
    };
    let mut inspector = Session::open(url).await?;
    let mut changed = 0;
    let outcome = async {
        let frames = inspector.frame_worlds(&shared.extension.name).await?;
        for frame in &frames {
            changed += usize::from(sync_frame(shared, &tab, &mut inspector, frame).await?);
        }
        Ok::<_, Error>(())
    }
    .await;
    inspector.close().await;
    outcome.map(|()| changed)
}

/// The extension's host access and the content scripts it registered at runtime, read together.
const EXTENSION_STATE: &str = r"Promise.all([
  chrome.permissions.getAll(),
  chrome.scripting?.getRegisteredContentScripts?.() ?? [],
])";

/// Merges `registered` into the loaded and the swapped build alike, and keeps it for the builds
/// still to come; returns the build that runs now. A build the client swapped in meanwhile is left
/// as the client merged it.
fn merge_registered(
    shared: &Shared,
    registered: Vec<ContentScriptEntry>,
) -> Result<Arc<PageRefresh>> {
    let (loaded, swapped) = {
        let state = shared.state();
        (Arc::clone(&state.loaded), state.swapped.clone())
    };
    let merge = |refresh: &Arc<PageRefresh>| -> Result<Arc<PageRefresh>> {
        if refresh.registered() == registered.as_slice() {
            return Ok(Arc::clone(refresh));
        }
        Ok(Arc::new(refresh.with_registered(registered.clone())?))
    };
    let merged_loaded = merge(&loaded)?;
    let merged_swapped = swapped.as_ref().map(merge).transpose()?;
    let mut state = shared.state();
    state.registered = registered;
    if Arc::ptr_eq(&state.loaded, &loaded) {
        state.loaded = merged_loaded;
    }
    let is_swapped_current = match (&state.swapped, &swapped) {
        (Some(current), Some(read)) => Arc::ptr_eq(current, read),
        (current, read) => current.is_none() && read.is_none(),
    };
    if is_swapped_current {
        state.swapped = merged_swapped;
    }
    Ok(state
        .swapped
        .clone()
        .unwrap_or_else(|| Arc::clone(&state.loaded)))
}

/// The host access the extension holds and the content scripts it registered at runtime. An
/// extension with no background has nothing to ask and can register nothing, so it is taken to
/// hold what its content scripts match.
async fn extension_state(shared: &Shared) -> Result<(HostAccess, Vec<ContentScriptEntry>)> {
    let unasked = {
        let state = shared.state();
        let loaded = &state.loaded;
        loaded.background.is_none().then(|| HostAccess {
            origins: loaded.matches.clone(),
        })
    };
    if let Some(access) = unasked {
        return Ok((access, Vec::new()));
    }
    let read = relay::in_worker(shared, EXTENSION_STATE)
        .await?
        .map_err(Error::Protocol)?;
    Ok(serde_json::from_value(read)?)
}

async fn reconcile(shared: &Shared) -> Result<usize> {
    let (access, registered) = extension_state(shared).await?;
    // What a frame starts is the build that runs now, the swapped one once there is one
    let loaded = merge_registered(shared, registered)?;
    let documents = {
        let mut state = shared.state();
        state.access = access.clone();
        state.documents.clone()
    };
    let list = http::get(shared.port, TARGETS_PATH).await?;
    let targets: Vec<CdpTarget> = serde_json::from_str(&list)?;
    let open: Vec<(String, &str)> = documents
        .into_iter()
        .filter_map(|(session, target_id)| {
            let target = targets.iter().find(|target| target.id.0 == target_id)?;
            Some((session, target.debugger_url()?))
        })
        .collect();
    let mut changed = 0;
    // A tab still loading can be too busy to answer, so the ones that failed get a second turn
    // once the rest are done
    let mut busy = Vec::new();
    for (session, url) in open {
        match sync_target(shared, &session, url, &loaded, &access).await {
            Ok(count) => changed += count,
            Err(_) => busy.push((session, url)),
        }
    }
    for (session, url) in busy {
        match sync_target(shared, &session, url, &loaded, &access).await {
            Ok(count) => changed += count,
            Err(error) => tracing::warn!("a tab was left as it was: {error}"),
        }
    }
    Ok(changed)
}

/// Brings every open frame in line, `reason` naming why for the log.
pub(super) async fn run(shared: Arc<Shared>, reason: &'static str) {
    let _one_at_a_time = shared.reconciling.lock().await;
    match reconcile(&shared).await {
        Ok(0) => {}
        Ok(changed) => tracing::info!(
            "{reason} - brought {changed} open frame(s) in line with the content scripts"
        ),
        Err(error) => tracing::warn!("{reason} - open frames were left as they were: {error}"),
    }
}
