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
use crate::content_scripts::World;
use crate::driver::{ledger, BrowserDriver, PAGE_REFRESH_TIMEOUT};
use crate::error::{Error, Result};
use crate::refresh::{PageRefresh, Script};
use crate::swap::{SwapOrder, SwapSettings};
use crate::types::Port;

const ROOT_ACTOR: &str = "root";
const EVALUATION_RESULT_TYPE: &str = "evaluationResult";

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

/// The scripts the page's own world is handed: the manifest's, and those the extension injected
/// itself, which its ledger tells.
async fn page_copies<'refresh>(
    connection: &mut Connection,
    console: &str,
    refresh: &'refresh PageRefresh,
) -> Result<Vec<&'refresh Script>> {
    let swap = &refresh.swap;
    let mut scripts: Vec<&Script> = refresh
        .page_scripts
        .iter()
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

/// Hands the page's own world its scripts as the project's swap settings say.
async fn hand_over(
    connection: &mut Connection,
    console: &str,
    refresh: &PageRefresh,
) -> Result<()> {
    let swap = &refresh.swap;
    let scripts = page_copies(connection, console, refresh).await?;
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
    evaluate(connection, &console, &refresh.style_expression).await?;
    hand_over(connection, &console, refresh).await?;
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
}
