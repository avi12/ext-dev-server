//! The temporarily installed add-on over RDP: its origin, the documents it runs (background,
//! tabs, popup) as its watcher announces them, and the updates its pages are handed.

use serde_json::{json, Value};
use tokio::time::timeout;

use crate::driver::rdp::connection::Connection;
use crate::driver::rdp::page_world::tab_console;
use crate::driver::rdp::{evaluate, evaluate_awaited, field, text_at, ROOT_ACTOR};
use crate::driver::PAGE_REFRESH_TIMEOUT;
use crate::error::{Error, Result};
use crate::pages::expressions::{CLOSE, HOT_APPLIED, RELOAD, RUNS_HOT_BUNDLE};
use crate::pages::{PageAction, PagePlan, PageUpdate};

const MANIFEST_FILE_NAME: &str = "manifest.json";
/// The watcher's target type of documents, the add-on's background page among them.
const FRAME_TARGETS: &str = "frame";
const TARGET_AVAILABLE_TYPE: &str = "target-available-form";
const EXTENSION_SCHEME: &str = "moz-extension://";
/// The page Firefox makes for `background.scripts`.
const GENERATED_BACKGROUND_PAGE: &str = "/_generated_background_page.html";

/// True in the add-on's background document, in either manifest version.
const IS_BACKGROUND: &str = "globalThis.browser?.extension?.getBackgroundPage?.() === window";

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
async fn temporary_addon(connection: &mut Connection) -> Result<Option<Value>> {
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
pub(super) async fn extension_origin(connection: &mut Connection) -> Result<Option<String>> {
    let addon = temporary_addon(connection).await?;
    Ok(addon.as_ref().and_then(origin_of).map(str::to_owned))
}

/// The add-on's documents, the background page first. Its watcher announces each of them before it
/// answers `watchTargets`.
async fn documents(connection: &mut Connection, addon: &Value) -> Result<Vec<Document>> {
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
    // An open tab can be announced before the background
    documents.sort_by_key(|document| !document.url.ends_with(GENERATED_BACKGROUND_PAGE));
    Ok(documents)
}

/// The temporarily installed add-on's live documents.
async fn live_documents(connection: &mut Connection) -> Result<Vec<Document>> {
    match temporary_addon(connection).await? {
        Some(addon) => documents(connection, &addon).await,
        None => Ok(Vec::new()),
    }
}

/// The console of the background document among `documents`. A `background.page` has a name of
/// its own, so each document is asked whether it is that one.
async fn background_among(
    connection: &mut Connection,
    documents: &[Document],
) -> Result<Option<String>> {
    for document in documents {
        if document.url.ends_with(GENERATED_BACKGROUND_PAGE) {
            return Ok(Some(document.console.clone()));
        }
        let reply = evaluate(connection, &document.console, IS_BACKGROUND).await?;
        let is_background = reply.get("result") == Some(&Value::Bool(true));
        if is_background {
            return Ok(Some(document.console.clone()));
        }
    }
    Ok(None)
}

/// The console of the temporarily installed add-on's background page, if it is awake: a
/// suspended event page has none.
pub(super) async fn background_console(connection: &mut Connection) -> Result<Option<String>> {
    let documents = live_documents(connection).await?;
    background_among(connection, &documents).await
}

/// The console of the background page, or, while it sleeps, of another of the add-on's pages.
pub(super) async fn any_console(connection: &mut Connection) -> Result<Option<String>> {
    let documents = live_documents(connection).await?;
    let background = background_among(connection, &documents).await?;
    let first = documents.into_iter().next();
    Ok(background.or_else(|| first.map(|document| document.console)))
}

/// The value of `expression` in the add-on's background, through its own web console, which
/// hands a value back as a grip: the value crosses as JSON text instead.
pub(super) async fn evaluate_in_addon(
    connection: &mut Connection,
    expression: &str,
) -> Result<Option<Value>> {
    let Some(console) = background_console(connection).await? else {
        return Ok(None);
    };
    let text = format!("(async () => JSON.stringify(await ({expression})) ?? \"null\")()");
    let evaluated = evaluate_awaited(connection, &console, &text).await?;
    if let Some(thrown) = field(&evaluated, "exceptionMessage") {
        return Err(Error::Protocol(thrown.to_owned()));
    }
    let json = text_at(&evaluated, "/result")?;
    Ok(Some(serde_json::from_str(&json)?))
}

/// Swaps the changed components into a page that runs its hot bundle; tells whether each one took.
async fn swap_components(
    connection: &mut Connection,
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
async fn update_page(connection: &mut Connection, page: Reach, update: &PageUpdate) -> Result<()> {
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
pub(super) async fn refresh_extension_pages(
    connection: &mut Connection,
    plan: &PagePlan,
) -> Result<usize> {
    let Some(addon) = temporary_addon(connection).await? else {
        return Ok(0);
    };
    let Some(origin) = origin_of(&addon) else {
        return Ok(0);
    };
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
    let mut updated = 0;
    for (page, update) in pages {
        match timeout(PAGE_REFRESH_TIMEOUT, update_page(connection, page, update)).await {
            Ok(Ok(())) => updated += 1,
            Ok(Err(error)) => tracing::warn!("RDP update of an extension page skipped: {error}"),
            Err(_elapsed) => tracing::warn!("an extension page stopped answering"),
        }
    }
    Ok(updated)
}
