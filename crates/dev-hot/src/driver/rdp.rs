//! Firefox's remote debugging protocol: the extension is installed as a temporary add-on (which
//! needs no automation flags) and each open page is evaluated into through its tab's web console.
//! One connection serves one operation and is dropped afterwards.

mod connection;
mod packet;
mod prefs;

use std::future::{ready, Future};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::time::timeout;

use self::connection::Connection;
pub use self::packet::{encode_packet, PacketDecoder};
pub use self::prefs::PrefValue;
use crate::content_scripts::{ContentScriptEntry, FrameUrl, World};
use crate::driver::{ledger, BrowserDriver, PAGE_REFRESH_TIMEOUT};
use crate::error::{Error, Result};
use crate::pages::expressions::{CLOSE, RELOAD};
use crate::pages::hot::ServedScripts;
use crate::pages::{PageAction, PagePlan, PageUpdate};
use crate::refresh::{PageRefresh, Script};
use crate::swap::{SwapOrder, SwapSettings};
use crate::types::Port;

const ROOT_ACTOR: &str = "root";
const EVALUATION_RESULT_TYPE: &str = "evaluationResult";
const MANIFEST_FILE_NAME: &str = "manifest.json";
/// The content scripts the add-on registered at runtime, or none without `scripting`.
const REGISTERED_EXPRESSION: &str = "browser.scripting?.getRegisteredContentScripts?.() ?? []";

/// A client of one Firefox's debugger server, installing the extension from one build output.
#[derive(Debug, Clone)]
pub struct RdpClient {
    port: Port,
    extension_directory: PathBuf,
}

/// The string at `pointer`, or a protocol error naming what is missing.
fn text_at(packet: &Value, pointer: &'static str) -> Result<String> {
    packet
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Error::Protocol(format!("no {pointer} in {packet}")))
}

/// A tab's top frame at `url`, the one frame the web console reaches.
const fn top_frame(url: &str) -> FrameUrl<'_> {
    FrameUrl {
        url,
        parent_url: None,
        is_top: true,
    }
}

/// The string a packet holds under `key`.
fn field<'packet>(packet: &'packet Value, key: &str) -> Option<&'packet str> {
    packet.get(key).and_then(Value::as_str)
}

/// The packet carrying the result of `expression`: each evaluation replies at once with an id, and
/// later with its result as an event.
async fn evaluate(connection: &mut Connection, console: &str, expression: &str) -> Result<Value> {
    let evaluation = json!({ "to": console, "type": "evaluateJSAsync", "text": expression });
    let reply = connection.request(evaluation).await?;
    let result_id = text_at(&reply, "/resultID")?;
    connection
        .wait_for(|packet| {
            field(packet, "type") == Some(EVALUATION_RESULT_TYPE)
                && field(packet, "resultID") == Some(result_id.as_str())
        })
        .await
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

/// `moz-extension://<uuid>/` of the temporarily installed add-on.
async fn extension_origin(connection: &mut Connection) -> Result<Option<String>> {
    let addon = temporary_addon(connection).await?;
    Ok(addon
        .as_ref()
        .and_then(|addon| field(addon, "manifestURL"))
        .and_then(|url| url.strip_suffix(MANIFEST_FILE_NAME))
        .map(str::to_owned))
}

/// The value of `expression` in the add-on's background, through its own web console, which
/// hands a value back as a grip: the value crosses as JSON text instead.
async fn evaluate_in_addon(connection: &mut Connection, expression: &str) -> Result<Option<Value>> {
    let Some(addon) = temporary_addon(connection).await? else {
        return Ok(None);
    };
    let actor = text_at(&addon, "/actor")?;
    let target = connection
        .request(json!({ "to": actor, "type": "getTarget" }))
        .await?;
    let console = text_at(&target, "/form/consoleActor")?;
    let text = format!("JSON.stringify(await (async () => ({expression}))()) ?? \"null\"");
    let evaluated = evaluate(connection, &console, &text).await?;
    if let Some(thrown) = field(&evaluated, "exceptionMessage") {
        return Err(Error::Protocol(thrown.to_owned()));
    }
    let json = text_at(&evaluated, "/result")?;
    Ok(Some(serde_json::from_str(&json)?))
}

/// Hands one extension tab its update. The web console reaches the page alone, with no hold on
/// what it loads, so a hot page reloads.
async fn update_tab(connection: &mut Connection, tab: &str, update: &PageUpdate) -> Result<()> {
    let target = connection
        .request(json!({ "to": tab, "type": "getTarget" }))
        .await?;
    let console = text_at(&target, "/frame/consoleActor")?;
    let expression = match update.action {
        PageAction::Styles => update.style_expression.as_str(),
        PageAction::Close => CLOSE,
        PageAction::Reload | PageAction::Hot { .. } => RELOAD,
    };
    evaluate(connection, &console, expression).await?;
    Ok(())
}

/// The scripts the page's own world is handed: the manifest's, and those the extension injected
/// itself, which its ledger tells.
async fn page_copies<'refresh>(
    connection: &mut Connection,
    console: &str,
    refresh: &'refresh PageRefresh,
    url: &str,
) -> Result<Vec<&'refresh Script>> {
    let swap = &refresh.swap;
    let in_tab = refresh.frame_scripts(top_frame(url), None).page;
    let mut scripts: Vec<&Script> = refresh
        .page_scripts
        .iter()
        .filter(|script| in_tab.contains(&script.file.as_str()))
        .filter(|script| !swap.is_reloaded_for(&script.file))
        .collect();
    if !swap.is_ledger_kept() {
        return Ok(scripts);
    }
    // The add-on's origin is never seen from the page, so any add-on's calls are recorded
    let install = ledger::install(None, World::Main, &swap.restored_globals)?;
    evaluate(connection, console, &install).await?;
    for script in &refresh.injected_scripts {
        let is_running = evaluate(connection, console, &ledger::has(&script.file)?).await?;
        if is_running.get("result") == Some(&Value::Bool(true)) {
            scripts.push(script);
        }
    }
    Ok(scripts)
}

/// Releases the copies the page's ledger knows of each script, all of them or all but the new one.
async fn release_old_copies(
    connection: &mut Connection,
    console: &str,
    scripts: &[&Script],
    is_new_kept: bool,
) -> Result<()> {
    for script in scripts {
        let keep = is_new_kept.then_some(script.copy.as_str());
        evaluate(
            connection,
            console,
            &ledger::release(Some(&script.file), keep)?,
        )
        .await?;
    }
    Ok(())
}

/// Hands the page's own world of the tab at `url` its scripts as the project's swap settings say.
async fn hand_over(
    connection: &mut Connection,
    console: &str,
    refresh: &PageRefresh,
    url: &str,
) -> Result<()> {
    let swap = &refresh.swap;
    let scripts = page_copies(connection, console, refresh, url).await?;
    let is_new_first = swap.order == SwapOrder::NewFirst;
    let is_ledger_kept = swap.is_ledger_kept();
    if is_ledger_kept && !is_new_first {
        release_old_copies(connection, console, &scripts, false).await?;
    }
    if let Some(cleanup) = ledger::cleanup(&swap.cleanup_selectors)? {
        evaluate(connection, console, &cleanup).await?;
    }
    for script in &scripts {
        evaluate(connection, console, &script.source).await?;
    }
    if is_ledger_kept && is_new_first {
        release_old_copies(connection, console, &scripts, true).await?;
    }
    for script in &scripts {
        for event in swap.replays_of(&script.file) {
            evaluate(connection, console, &ledger::replay(&script.copy, event)?).await?;
        }
    }
    Ok(())
}

/// A tab's web console evaluates in the page's own context regardless of the page's CSP. Tells
/// whether the tab lacked the scripts and was handed them, or reloaded for a script that is never
/// swapped.
async fn refresh_tab(
    connection: &mut Connection,
    tab: &str,
    refresh: &PageRefresh,
    url: &str,
) -> Result<bool> {
    let target = connection
        .request(json!({ "to": tab, "type": "getTarget" }))
        .await?;
    let console = text_at(&target, "/frame/consoleActor")?;
    let stale = evaluate(connection, &console, &refresh.is_stale_expression()).await?;
    if stale.get("result") != Some(&Value::Bool(true)) {
        return Ok(false);
    }
    if refresh.is_reloaded_on(url) {
        let reload = json!({ "to": tab, "type": "reloadDescriptor", "bypassCache": false });
        connection.request(reload).await?;
        return Ok(true);
    }
    let style_sheets = refresh.frame_scripts(top_frame(url), None).style_sheets;
    evaluate(
        connection,
        &console,
        &refresh.style_expression_for(&style_sheets)?,
    )
    .await?;
    hand_over(connection, &console, refresh, url).await?;
    evaluate(connection, &console, &refresh.mark_expression()).await?;
    Ok(true)
}

impl RdpClient {
    /// A client for the debugger server on `port`.
    pub const fn new(port: Port, extension_directory: PathBuf) -> Self {
        Self {
            port,
            extension_directory,
        }
    }

    /// Installs the unpacked extension at `addon_path`, a path as the browser's own file system
    /// names it, as a temporary add-on; an installed one with the same id is replaced.
    pub async fn install_temporary_addon(&self, addon_path: &str) -> Result<()> {
        let mut connection = Connection::open(self.port).await?;
        let root = connection
            .request(json!({ "to": ROOT_ACTOR, "type": "getRoot" }))
            .await?;
        let addons = text_at(&root, "/addonsActor")?;
        let install = json!({
            "to": addons,
            "type": "installTemporaryAddon",
            "addonPath": addon_path,
        });
        let reply = connection.request(install).await?;
        text_at(&reply, "/addon/id")?;
        Ok(())
    }

    /// Resolves once the debugger server goes away: the browser closed or stopped debugging.
    pub async fn wait_closed(&self) -> Result<()> {
        Connection::open(self.port)
            .await?
            .drain_until_closed()
            .await;
        Ok(())
    }
}

impl BrowserDriver for RdpClient {
    /// The web console reaches the page's own context alone.
    fn is_extension_reachable(&self) -> bool {
        false
    }

    /// A page that loads after a swap is found by polling instead.
    fn is_load_intercepted(&self) -> bool {
        false
    }

    fn intercept_loads(&self, _swapped: Option<Arc<PageRefresh>>) {}

    fn swap_background(
        &self,
        _background: &Script,
        _swap: &SwapSettings,
    ) -> impl Future<Output = Result<bool>> + Send {
        ready(Ok(false))
    }

    fn redraw_icon(&self) -> impl Future<Output = Result<bool>> + Send {
        ready(Ok(false))
    }

    /// Installing an installed temporary add-on again is how Firefox reloads it.
    async fn reload_extension(&self, _loaded: &PageRefresh) -> Result<()> {
        let directory = self.extension_directory.to_string_lossy();
        self.install_temporary_addon(&directory).await
    }

    /// Firefox applies a static theme as it installs it, and installing it again replaces the
    /// running one in place.
    async fn repaint_theme(&self, theme: &PageRefresh) -> Result<()> {
        self.reload_extension(theme).await
    }

    async fn refresh_pages(&self, refresh: &PageRefresh) -> Result<usize> {
        let mut connection = Connection::open(self.port).await?;
        let reply = connection
            .request(json!({ "to": ROOT_ACTOR, "type": "listTabs" }))
            .await?;
        let tabs = reply.get("tabs").and_then(Value::as_array);
        let matching = tabs.into_iter().flatten().filter_map(|tab| {
            let url = field(tab, "url").unwrap_or_default();
            refresh
                .is_matching(url)
                .then_some((field(tab, "actor")?, url))
        });
        let mut reached = 0;
        for (tab, url) in matching {
            let refreshing = refresh_tab(&mut connection, tab, refresh, url);
            match timeout(PAGE_REFRESH_TIMEOUT, refreshing).await {
                Ok(Ok(is_swapped)) => reached += usize::from(is_swapped),
                Ok(Err(error)) => tracing::warn!("RDP refresh of a tab skipped: {error}"),
                Err(_elapsed) => tracing::warn!("a tab stopped answering"),
            }
        }
        Ok(reached)
    }

    /// The add-on's background page, through its own web console; an event page that is
    /// suspended is not reached.
    async fn evaluate_in_background(&self, expression: &str) -> Result<Option<Value>> {
        let mut connection = Connection::open(self.port).await?;
        evaluate_in_addon(&mut connection, expression).await
    }

    async fn registered_content_scripts(&self) -> Result<Vec<ContentScriptEntry>> {
        let registered = self
            .evaluate_in_background(REGISTERED_EXPRESSION)
            .await?
            .unwrap_or_default();
        Ok(serde_json::from_value(registered).unwrap_or_default())
    }

    /// The web console can't hold a page's requests, so no page runs hot.
    fn serve_hot_scripts(&self, _scripts: ServedScripts) -> bool {
        false
    }

    /// Reaches extension pages open as tabs; the popup panel and sidebar are not tabs.
    async fn refresh_extension_pages(&self, plan: &PagePlan) -> Result<usize> {
        let mut connection = Connection::open(self.port).await?;
        let Some(origin) = extension_origin(&mut connection).await? else {
            return Ok(0);
        };
        let reply = connection
            .request(json!({ "to": ROOT_ACTOR, "type": "listTabs" }))
            .await?;
        let tabs: Vec<(String, &PageUpdate)> = reply
            .get("tabs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|tab| {
                let path = field(tab, "url")?.strip_prefix(origin.as_str())?;
                Some((field(tab, "actor")?.to_owned(), plan.update_for(path)?))
            })
            .collect();
        let mut updated = 0;
        for (tab, update) in tabs {
            match timeout(
                PAGE_REFRESH_TIMEOUT,
                update_tab(&mut connection, &tab, update),
            )
            .await
            {
                Ok(Ok(())) => updated += 1,
                Ok(Err(error)) => tracing::warn!("RDP update of an extension tab skipped: {error}"),
                Err(_elapsed) => tracing::warn!("an extension tab stopped answering"),
            }
        }
        Ok(updated)
    }
}
