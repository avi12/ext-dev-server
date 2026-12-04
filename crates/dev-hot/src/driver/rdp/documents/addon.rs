//! The temporarily installed add-on over RDP: its origin, the documents it runs (background,
//! tabs, popup) as its watcher announces them, and the updates its pages are handed.

use futures_util::future::join_all;
use serde_json::{json, Value};
use tokio::time::timeout;

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::documents::page_world::tab_console;
use crate::driver::rdp::lifecycle::own_addon::OWN_ADDON;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::wire::replies::{
    Actor, Addon, Addons, ConsoleActor, DocumentTarget, Header, TabActor, Tabs, TargetAvailable,
};
use crate::driver::rdp::{evaluate, evaluate_json, ROOT_ACTOR};
use crate::driver::PAGE_REFRESH_TIMEOUT;
use crate::error::Result;
use crate::extension::pages::expressions::{CLOSE, HOT_APPLIED, RELOAD, RUNS_HOT_BUNDLE};
use crate::extension::pages::{PageAction, PagePlan, PageUpdate};
use crate::types::Port;

const MANIFEST_FILE_NAME: &str = "manifest.json";
/// The watcher's target type of documents, the add-on's background page among them.
const FRAME_TARGETS: &str = "frame";
const TARGET_AVAILABLE_TYPE: &str = "target-available-form";
const EXTENSION_SCHEME: &str = "moz-extension://";
/// The address of the temporary add-on's background document while it runs, else `null`. Asked
/// before its watcher attaches: Firefox counts that as developer tools, and an idle timer that
/// expires meanwhile is dropped, leaving the event page awake until its next event. Restarting
/// the timer, as an event does, lets it outlast the connection.
const BACKGROUND_EXPRESSION: &str = r#"(() => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.id === __OWN_ADDON__)?.extension;
  if (extension?.backgroundState !== "running") return null;
  extension.emit("background-script-reset-idle", { reason: "event" });
  return extension.baseURI.resolve(extension.manifest.background?.page ?? "_generated_background_page.html");
})()"#;

/// Tells a page that was open before an install.
const MARK_OUTLIVED: &str = r#"window[Symbol.for("ext-dev-server.outlived")] = true"#;
const RELOAD_OUTLIVED: &str =
    r#"if (window[Symbol.for("ext-dev-server.outlived")]) location.reload()"#;

/// Where an extension page is reached: its own console, or a tab whose console is yet to be asked.
enum Reach {
    Console(ConsoleActor),
    Tab(TabActor),
}

/// The add-on the dev server installed, as `listAddons` lists it.
async fn temporary_addon(connection: &Connection) -> Result<Option<Addon>> {
    let Addons { addons } = connection
        .query(json!({ "to": ROOT_ACTOR, "type": "listAddons" }))
        .await?;
    let mut temporary: Vec<Addon> = addons
        .into_iter()
        .filter(|addon| addon.is_temporarily_installed)
        .collect();
    // Another temporary one may be left from an earlier session
    let is_ambiguous = temporary.len() > 1;
    if is_ambiguous {
        let own = value_in_parent(connection, OWN_ADDON).await?;
        temporary.retain(|addon| own.as_str() == Some(addon.id.as_str()));
    }
    Ok(temporary.into_iter().next())
}

/// `moz-extension://<uuid>/` of an add-on.
fn origin_of(addon: &Addon) -> Option<&str> {
    addon
        .manifest_url
        .as_deref()?
        .strip_suffix(MANIFEST_FILE_NAME)
}

/// `moz-extension://<uuid>/` of the temporarily installed add-on.
pub(in crate::driver::rdp) async fn extension_origin(
    connection: &Connection,
) -> Result<Option<String>> {
    let addon = temporary_addon(connection).await?;
    Ok(addon.as_ref().and_then(origin_of).map(str::to_owned))
}

/// The add-on's documents. Its watcher announces each of them before it answers `watchTargets`.
async fn documents(connection: &Connection, addon: &Addon) -> Result<Vec<DocumentTarget>> {
    let Some(actor) = &addon.actor else {
        return Ok(Vec::new());
    };
    let watcher: Actor = connection
        .query(json!({ "to": actor, "type": "getWatcher", "isServerTargetSwitchingEnabled": true }))
        .await?;
    let watching =
        json!({ "to": watcher.actor, "type": "watchTargets", "targetType": FRAME_TARGETS });
    connection.request(watching).await?;
    let is_announcement = |packet: &Value| Header::read(packet).kind == Some(TARGET_AVAILABLE_TYPE);
    let announced = std::iter::from_fn(|| connection.received(is_announcement));
    Ok(announced
        .filter_map(|packet| serde_json::from_value::<TargetAvailable>(packet).ok())
        .map(|available| available.target)
        .filter(|document| document.url.starts_with(EXTENSION_SCHEME))
        .collect())
}

/// The address of the running background document, restarting its idle timer; `None` while an
/// event page sleeps.
async fn running_background(connection: &Connection) -> Result<Option<String>> {
    let address = value_in_parent(connection, BACKGROUND_EXPRESSION).await?;
    Ok(address.as_str().map(str::to_owned))
}

/// The console of the temporarily installed add-on's background page, if it is awake: never that
/// of another of its documents, and a sleeping one is not attached to.
pub(in crate::driver::rdp) async fn background_console(
    connection: &Connection,
) -> Result<Option<ConsoleActor>> {
    let Some(addon) = temporary_addon(connection).await? else {
        return Ok(None);
    };
    let Some(background) = running_background(connection).await? else {
        return Ok(None);
    };
    let documents = documents(connection, &addon).await?;
    Ok(documents
        .into_iter()
        .find(|document| document.url == background)
        .map(|document| document.console_actor))
}

/// The console of the background page, or, while it sleeps, of another of the add-on's pages.
pub(in crate::driver::rdp) async fn any_console(
    connection: &Connection,
) -> Result<Option<ConsoleActor>> {
    let Some(addon) = temporary_addon(connection).await? else {
        return Ok(None);
    };
    let background = running_background(connection).await?;
    let mut documents = documents(connection, &addon).await?;
    // The background goes first; the sort keeps the others in the order they were announced
    documents.sort_by_key(|document| background.as_deref() != Some(document.url.as_str()));
    Ok(documents
        .into_iter()
        .next()
        .map(|document| document.console_actor))
}

/// The value of `expression` in the add-on's background, through its own web console.
pub(in crate::driver::rdp) async fn evaluate_in_addon(
    connection: &Connection,
    expression: &str,
) -> Result<Option<Value>> {
    let Some(console) = background_console(connection).await? else {
        return Ok(None);
    };
    Ok(Some(evaluate_json(connection, &console, expression).await?))
}

/// Marks each of the add-on's pages open now, so the ones an install leaves open are told apart
/// from those opened over the new add-on.
pub(in crate::driver::rdp) async fn mark_open_pages(port: Port) -> Result<()> {
    evaluate_in_pages(port, MARK_OUTLIVED).await
}

/// Reloads the pages marked before an install that it left open, as a phone leaves the popup:
/// they still show the replaced build, which no later update would tell apart.
pub(in crate::driver::rdp) async fn reload_outlived_pages(port: Port) -> Result<()> {
    evaluate_in_pages(port, RELOAD_OUTLIVED).await
}

/// Evaluates `expression` in each of the add-on's documents but its background's, on a
/// connection of its own: one that keeps watching the add-on stalls the others that evaluate in
/// it.
async fn evaluate_in_pages(port: Port, expression: &str) -> Result<()> {
    let connection = &Connection::open(port).await?;
    let Some(addon) = temporary_addon(connection).await? else {
        return Ok(());
    };
    let background = running_background(connection).await?;
    for document in documents(connection, &addon).await? {
        let is_background = background.as_deref() == Some(document.url.as_str());
        if is_background {
            continue;
        }
        let evaluation = evaluate(connection, &document.console_actor, expression);
        match timeout(PAGE_REFRESH_TIMEOUT, evaluation).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::debug!("an extension page was not reached: {error}"),
            Err(_elapsed) => tracing::debug!("an extension page stopped answering"),
        }
    }
    Ok(())
}

/// Swaps the changed components into a page that runs its hot bundle; tells whether each one took.
async fn swap_components(
    connection: &Connection,
    console: &ConsoleActor,
    expressions: &[String],
) -> Result<bool> {
    for expression in expressions {
        let outcome = evaluate(connection, console, expression).await?;
        let is_applied = outcome.text() == Some(HOT_APPLIED);
        if !is_applied {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Hands one extension page its update.
async fn update_page(connection: &Connection, page: Reach, update: &PageUpdate) -> Result<()> {
    let console = match page {
        Reach::Console(console) => console,
        Reach::Tab(tab) => tab_console(connection, &tab).await?,
    };
    let expression = match &update.action {
        PageAction::Styles => update.style_expression.as_str(),
        PageAction::Close => CLOSE,
        PageAction::Reload => RELOAD,
        PageAction::Hot { expressions } => {
            evaluate(connection, &console, &update.style_expression).await?;
            if swap_components(connection, &console, expressions).await? {
                return Ok(());
            }
            tracing::info!(
                "{} has no hot boundary for this change - reloading",
                update.file
            );
            RELOAD
        }
        PageAction::Join => {
            let running = evaluate(connection, &console, RUNS_HOT_BUNDLE).await?;
            if running.is_true() {
                return Ok(());
            }
            tracing::info!(
                "{} opened before its hot bundle - reloading it onto it",
                update.file
            );
            RELOAD
        }
    };
    evaluate(connection, &console, expression).await?;
    Ok(())
}

/// Hands every open extension page its part of `plan`; returns how many were handed one. The
/// add-on's watcher reaches the popup, which no tab lists by its address.
pub(in crate::driver::rdp) async fn refresh_extension_pages(
    connection: &Connection,
    plan: &PagePlan,
) -> Result<usize> {
    let Some(addon) = temporary_addon(connection).await? else {
        return Ok(0);
    };
    let Some(origin) = origin_of(&addon) else {
        return Ok(0);
    };
    // Its answer is of no use here, only its restarting the background's idle timer
    running_background(connection).await?;
    let documents = documents(connection, &addon).await?;
    let Tabs { tabs } = connection
        .query(json!({ "to": ROOT_ACTOR, "type": "listTabs" }))
        .await?;
    let tabs: Vec<(String, Reach)> = tabs
        .into_iter()
        .filter(|tab| !documents.iter().any(|document| document.url == tab.url))
        .map(|tab| (tab.url, Reach::Tab(tab.actor)))
        .collect();
    let pages: Vec<(Reach, &PageUpdate)> = documents
        .into_iter()
        .map(|document| (document.url, Reach::Console(document.console_actor)))
        .chain(tabs)
        .filter_map(|(url, page)| Some((page, plan.update_for(url.strip_prefix(origin)?)?)))
        .collect();
    let updating = pages
        .into_iter()
        .map(|(page, update)| timeout(PAGE_REFRESH_TIMEOUT, update_page(connection, page, update)));
    let mut updated = 0;
    for outcome in join_all(updating).await {
        match outcome {
            Ok(Ok(())) => updated += 1,
            Ok(Err(error)) => tracing::warn!("RDP update of an extension page skipped: {error}"),
            Err(_elapsed) => tracing::warn!("an extension page stopped answering"),
        }
    }
    Ok(updated)
}
