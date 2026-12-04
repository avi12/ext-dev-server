//! Starting and stopping the extension's scripts in one frame.

use std::path::Path;

use serde_json::json;

use crate::driver::cdp::protocol::relayed_world_name;
use crate::driver::cdp::session::frames::{FrameWorlds, WorldKind};
use crate::driver::cdp::session::tracking::isolated_ledger;
use crate::driver::cdp::session::Session;
use crate::driver::cdp::supervisor::reconcile::worlds::Worlds;
use crate::driver::cdp::supervisor::reconcile::{Tab, Wanted};
use crate::driver::cdp::supervisor::relay::{self, ShimConfig, PAGE_BINDING};
use crate::driver::cdp::supervisor::wire::protocol::{CreatedWorld, EvaluationReply};
use crate::driver::cdp::supervisor::{Relay, Shared};
use crate::error::Result;
use crate::extension::content_scripts::World;
use crate::extension::refresh::PageRefresh;

/// How WXT names a content script's "a newer copy started" event: `<id>:<entrypoint>:<event>`,
/// the id being `undefined` in the page's own world.
const STARTED_EVENT: &str = "wxt:content-script-started";
const PAGE_WORLD_ID: &str = "undefined";
const STOP_MESSAGE_ID: &str = "dev-server";
/// Takes the extension's APIs out of a relayed world no run of the dev server serves.
pub(super) const RETIRE_RELAY: &str = "delete globalThis.chrome; delete globalThis.browser;";

/// Tells each of `files` a newer copy of it started, in the world it runs in.
pub(super) fn stop_expressions<'file>(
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

pub(super) fn all_scripts(loaded: &PageRefresh, world: World) -> impl Iterator<Item = &str> {
    loaded
        .entries
        .iter()
        .filter(move |entry| entry.world == world)
        .flat_map(|entry| entry.scripts.iter().map(String::as_str))
}

/// Evaluates in one context of a session of the browser-wide connection.
async fn evaluate(shared: &Shared, session: &str, context_id: u64, expression: &str) -> Result<()> {
    let parameters = json!({ "expression": expression, "contextId": context_id });
    let reply = shared.call(session, "Runtime.evaluate", parameters).await?;
    let reply: EvaluationReply = serde_json::from_value(reply)?;
    if let Err(thrown) = reply.outcome() {
        tracing::warn!("a relayed content script threw as it started: {thrown}");
    }
    Ok(())
}

/// The relayed world's `chrome` for `tab`.
fn shim_of(shared: &Shared, tab: &Tab<'_>) -> Result<String> {
    let extension = &shared.extension;
    relay::page_shim(&ShimConfig {
        id: &extension.id,
        origin: &extension.origin,
        manifest: &tab.loaded.manifest,
        locales: tab.locales,
        locale: tab.locale,
        server: std::process::id(),
    })
}

/// Makes the frame's relayed world and starts the isolated scripts in it.
async fn start_relayed(
    shared: &Shared,
    tab: &Tab<'_>,
    frame: &FrameWorlds,
    wanted: &Wanted<'_>,
) -> Result<()> {
    let (session, loaded) = (tab.session, tab.loaded);
    let world_name = relayed_world_name(&shared.extension.origin);
    let parameters = json!({ "frameId": frame.frame_id, "worldName": world_name });
    let reply = shared
        .call(session, "Page.createIsolatedWorld", parameters)
        .await?;
    let CreatedWorld {
        execution_context_id: context_id,
    } = serde_json::from_value(reply)?;
    let binding = json!({ "name": PAGE_BINDING, "executionContextId": context_id });
    shared.call(session, "Runtime.addBinding", binding).await?;
    // Told before the world joins the relays, so a world never goes without its tab
    let identity = shared.state().frames.get(&frame.frame_id).copied();
    let tab_id = match identity {
        Some(identity) => Some(identity.tab_id),
        None => tab.tab_id(shared).await,
    };
    // A top frame's id is the same in every tab
    let extension_frame = match identity {
        Some(identity) => Some(identity.frame_id),
        None if frame.is_top => None,
        None => relay::frame_of(shared, session, context_id, &frame.url).await,
    };
    {
        let mut state = shared.state();
        // The browser hands back the world of the same name an earlier run made, which was stopped
        state.stopped.remove(&(session.to_owned(), context_id));
        state.relays.push(Relay {
            session: session.to_owned(),
            frame_id: frame.frame_id.clone(),
            context_id,
            tab_id,
            extension_frame,
            is_top: frame.is_top,
        });
    }
    evaluate(shared, session, context_id, &shim_of(shared, tab)?).await?;
    let ledger = isolated_ledger(Some(&shared.extension.origin), loaded)?;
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

/// Starts the isolated scripts in a world that already reaches the extension.
async fn run_isolated(
    shared: &Shared,
    inspector: &mut Session,
    context_id: u64,
    loaded: &PageRefresh,
    wanted: &Wanted<'_>,
) -> Result<()> {
    let ledger = isolated_ledger(Some(&shared.extension.origin), loaded)?;
    inspector.run_in(context_id, &ledger).await?;
    let styles = loaded.style_expression_for(&wanted.style_sheets)?;
    inspector.run_in(context_id, &styles).await?;
    for source in wanted
        .isolated
        .iter()
        .filter_map(|file| loaded.script_source(file))
    {
        inspector.run_in(context_id, source).await?;
    }
    Ok(())
}

/// Retires the copies in a relayed world and starts the loaded build's there, with the build's
/// messages: a world made after an earlier reload still reaches the extension, so it would
/// otherwise keep that build's scripts.
pub(super) async fn restart_relay(
    shared: &Shared,
    tab: &Tab<'_>,
    inspector: &mut Session,
    relay: &Relay,
    wanted: &Wanted<'_>,
) -> Result<()> {
    let extension_id = shared.extension.id.as_str();
    let stops = stop_expressions(all_scripts(tab.loaded, World::Isolated), extension_id);
    inspector
        .shut_down_world(relay.context_id, &stops, WorldKind::Linked)
        .await?;
    evaluate(
        shared,
        tab.session,
        relay.context_id,
        relay::RESET_EXPRESSION,
    )
    .await?;
    evaluate(
        shared,
        tab.session,
        relay.context_id,
        &shim_of(shared, tab)?,
    )
    .await?;
    run_isolated(shared, inspector, relay.context_id, tab.loaded, wanted).await
}

/// Retires a frame's relayed world once the browser's own copy of the scripts runs beside it:
/// its scripts are stopped, its `chrome` taken out, and it serves the extension no more.
pub(super) async fn retire_relay(
    shared: &Shared,
    tab: &Tab<'_>,
    inspector: &mut Session,
    relay: &Relay,
) -> Result<()> {
    let extension_id = shared.extension.id.as_str();
    let stops = stop_expressions(all_scripts(tab.loaded, World::Isolated), extension_id);
    inspector
        .shut_down_world(relay.context_id, &stops, WorldKind::Linked)
        .await?;
    evaluate(
        shared,
        tab.session,
        relay.context_id,
        relay::RESET_EXPRESSION,
    )
    .await?;
    inspector.run_in(relay.context_id, RETIRE_RELAY).await?;
    let mut state = shared.state();
    state.relays.retain(|kept| kept != relay);
    state
        .stopped
        .insert((tab.session.to_owned(), relay.context_id));
    Ok(())
}

/// Stops what serves a frame whose host access is gone: its live isolated worlds and its page
/// scripts. Each stopped world is remembered, so it is neither stopped twice nor counted as serving.
pub(super) async fn stop_frame(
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
pub(super) async fn start_frame(
    shared: &Shared,
    tab: &Tab<'_>,
    inspector: &mut Session,
    frame: &Worlds<'_>,
    wanted: &Wanted<'_>,
) -> Result<()> {
    let loaded = tab.loaded;
    if let Some(&context_id) = frame.stopped_linked.first() {
        run_isolated(shared, inspector, context_id, loaded, wanted).await?;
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
            // An earlier run's relayed world stops answering as the extension's
            if frame.frame.relayed.contains(&context_id) {
                inspector.run_in(context_id, RETIRE_RELAY).await?;
            }
        }
        shared.state().stopped.extend(
            frame
                .cut_off
                .iter()
                .map(|&context_id| (tab.session.to_owned(), context_id)),
        );
        start_relayed(shared, tab, frame.frame, wanted).await?;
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
