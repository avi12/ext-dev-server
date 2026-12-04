//! The temporarily installed add-on over RDP: its origin, the documents it runs (background,
//! tabs, popup) as its watcher announces them, and the updates its pages are handed.

use futures_util::future::join_all;
use serde_json::{json, Value};
use tokio::time::timeout;

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::documents::page_world::tab_console;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::{evaluate, evaluate_json, field, text_at, ROOT_ACTOR};
use crate::driver::PAGE_REFRESH_TIMEOUT;
use crate::error::Result;
use crate::extension::pages::expressions::{CLOSE, HOT_APPLIED, RELOAD, RUNS_HOT_BUNDLE};
use crate::extension::pages::{PageAction, PagePlan, PageUpdate};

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
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (extension?.backgroundState !== "running") return null;
  extension.emit("background-script-reset-idle", { reason: "event" });
  return extension.baseURI.resolve(extension.manifest.background?.page ?? "_generated_background_page.html");
})()"#;

/// One of the add-on's live documents.
struct Document {
    url: String,
    console: String,
}

/// Where an extension page is reached: its own console, or a tab whose console is yet to be asked.
enum Reach {
    Console(String),
    Tab(String),
}

/// The temporarily installed add-on, the one the dev server installed, as `listAddons` lists it.
async fn temporary_addon(connection: &Connection) -> Result<Option<Value>> {
    let mut reply = connection
        .request(json!({ "to": ROOT_ACTOR, "type": "listAddons" }))
        .await?;
    let addons = reply.get_mut("addons").and_then(Value::as_array_mut);
    Ok(addons
        .into_iter()
        .flatten()
        .map(Value::take)
        .find(|addon| addon.get("temporarilyInstalled") == Some(&Value::Bool(true))))
}

/// `moz-extension://<uuid>/` of an add-on.
fn origin_of(addon: &Value) -> Option<&str> {
    field(addon, "manifestURL")?.strip_suffix(MANIFEST_FILE_NAME)
}

/// `moz-extension://<uuid>/` of the temporarily installed add-on.
pub(in crate::driver::rdp) async fn extension_origin(
    connection: &Connection,
) -> Result<Option<String>> {
    let addon = temporary_addon(connection).await?;
    Ok(addon.as_ref().and_then(origin_of).map(str::to_owned))
}

/// The add-on's documents. Its watcher announces each of them before it answers `watchTargets`.
async fn documents(connection: &Connection, addon: &Value) -> Result<Vec<Document>> {
    let Some(actor) = field(addon, "actor") else {
        return Ok(Vec::new());
    };
    let watcher = connection
        .request(
            json!({ "to": actor, "type": "getWatcher", "isServerTargetSwitchingEnabled": true }),
        )
        .await?;
    let watcher = text_at(&watcher, "/actor")?;
    connection
        .request(json!({ "to": watcher, "type": "watchTargets", "targetType": FRAME_TARGETS }))
        .await?;
    let mut documents = Vec::new();
    while let Some(packet) =
        connection.received(|packet| field(packet, "type") == Some(TARGET_AVAILABLE_TYPE))
    {
        let url = text_at(&packet, "/target/url");
        let console = text_at(&packet, "/target/consoleActor");
        let (Ok(url), Ok(console)) = (url, console) else {
            continue;
        };
        if url.starts_with(EXTENSION_SCHEME) {
            documents.push(Document { url, console });
        }
    }
    Ok(documents)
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
) -> Result<Option<String>> {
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
        .map(|document| document.console))
}

/// The console of the background page, or, while it sleeps, of another of the add-on's pages.
pub(in crate::driver::rdp) async fn any_console(connection: &Connection) -> Result<Option<String>> {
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
        .map(|document| document.console))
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

/// Swaps the changed components into a page that runs its hot bundle; tells whether each one took.
async fn swap_components(
    connection: &Connection,
    console: &str,
    expressions: &[String],
) -> Result<bool> {
    for expression in expressions {
        let outcome = evaluate(connection, console, expression).await?;
        let is_applied = field(&outcome, "result") == Some(HOT_APPLIED);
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
            let is_running = running.get("result") == Some(&Value::Bool(true));
            if is_running {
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
    let reply = connection
        .request(json!({ "to": ROOT_ACTOR, "type": "listTabs" }))
        .await?;
    let tabs = reply
        .get("tabs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tab| {
            let url = field(tab, "url")?;
            let is_watched = documents.iter().any(|document| document.url == url);
            let actor = field(tab, "actor")?.to_owned();
            (!is_watched).then(|| (url.to_owned(), Reach::Tab(actor)))
        })
        .collect::<Vec<_>>();
    let pages: Vec<(Reach, &PageUpdate)> = documents
        .into_iter()
        .map(|document| (document.url, Reach::Console(document.console)))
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
