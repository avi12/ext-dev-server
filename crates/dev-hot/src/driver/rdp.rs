//! Firefox's remote debugging protocol: the extension is installed as a temporary add-on (which
//! needs no automation flags) and each open page is evaluated into through its tab's web console.
//! One connection serves one operation and is dropped afterwards.

mod addon;
mod background;
mod carry;
mod connection;
mod content_sheets;
mod extension_tabs;
mod host_access;
mod hot;
mod menus;
mod packet;
mod page_world;
mod prefs;
mod process_script;
mod reinstall;
mod restart;
mod resume;
mod state;
mod theme;

use std::future::{ready, Future};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::time::{sleep, timeout};

use self::addon::{background_console, evaluate_in_addon, extension_origin};
use self::connection::Connection;
pub use self::packet::{encode_packet, PacketDecoder};
use self::page_world::{hand_over, matching_tabs, tab_console, top_frame};
pub use self::prefs::PrefValue;
use self::resume::Resume;
use crate::content_scripts::ContentScriptEntry;
use crate::driver::{BrowserDriver, PAGE_REFRESH_TIMEOUT};
use crate::error::{Error, Result};
use crate::pages::hot::ServedScripts;
use crate::pages::PagePlan;
use crate::refresh::{PageRefresh, Script};
use crate::stage::Stages;
use crate::swap::SwapSettings;
use crate::types::Port;

/// The address of Firefox's new tab page.
const NEW_TAB_URL: &str = "about:newtab";
const ROOT_ACTOR: &str = "root";
/// Removes the stylesheet copies a document was handed.
const DROP_STYLE_COPIES: &str =
    r#"for (const copy of document.querySelectorAll("style[data-ext-dev-style]")) copy.remove()"#;
const EVALUATION_RESULT_TYPE: &str = "evaluationResult";
/// The content scripts the add-on registered at runtime, or none without `scripting`.
const REGISTERED_EXPRESSION: &str = "browser.scripting?.getRegisteredContentScripts?.() ?? []";

/// How often, and how many times, the first tab is asked to go to the start page.
const FIRST_TAB_DELAY: Duration = Duration::from_millis(100);
const FIRST_TAB_ATTEMPTS: u32 = 20;

/// A client of one Firefox's debugger server, installing the extension from one build output.
#[derive(Debug, Clone)]
pub struct RdpClient {
    port: Port,
    extension_directory: PathBuf,
    /// The hot bundles, once the hot compiler serves them.
    hot: Arc<OnceLock<ServedScripts>>,
    resume: Arc<Resume>,
    /// Where a theme's copies go, when the extension is one.
    themes: Option<Arc<Stages>>,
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
    evaluation_result(connection, evaluation).await
}

/// The packet carrying what the promise `expression` resolves to: the console awaits it as it
/// does a top-level `await`.
async fn evaluate_awaited(
    connection: &mut Connection,
    console: &str,
    expression: &str,
) -> Result<Value> {
    let evaluation = json!({
        "to": console,
        "type": "evaluateJSAsync",
        "text": expression,
        "mapped": { "await": true },
    });
    evaluation_result(connection, evaluation).await
}

/// What `expression` resolves to in `console`, which hands an object back as a grip: the value
/// crosses as JSON text instead.
async fn evaluate_json(
    connection: &mut Connection,
    console: &str,
    expression: &str,
) -> Result<Value> {
    let text = format!("(async () => JSON.stringify(await ({expression})) ?? \"null\")()");
    let evaluated = evaluate_awaited(connection, console, &text).await?;
    if let Some(thrown) = field(&evaluated, "exceptionMessage") {
        return Err(Error::Protocol(thrown.to_owned()));
    }
    let json = text_at(&evaluated, "/result")?;
    Ok(serde_json::from_str(&json)?)
}

async fn evaluation_result(connection: &mut Connection, evaluation: Value) -> Result<Value> {
    let reply = connection.request(evaluation).await?;
    let result_id = text_at(&reply, "/resultID")?;
    connection
        .wait_for(|packet| {
            field(packet, "type") == Some(EVALUATION_RESULT_TYPE)
                && field(packet, "resultID") == Some(result_id.as_str())
        })
        .await
}

/// A tab's web console evaluates in the page's own context regardless of the page's CSP. Tells
/// whether the tab lacked the scripts and was handed them, or was reloaded for a rebuilt script
/// that is never swapped.
async fn refresh_tab(
    connection: &mut Connection,
    tab: &str,
    refresh: &PageRefresh,
    url: &str,
) -> Result<bool> {
    if refresh.is_reloaded_on(url) {
        let reload = json!({ "to": tab, "type": "reloadDescriptor", "bypassCache": false });
        connection.request(reload).await?;
        return Ok(true);
    }
    let console = tab_console(connection, tab).await?;
    let stale = evaluate(connection, &console, &refresh.is_stale_expression()).await?;
    let is_stale = stale.get("result") == Some(&Value::Bool(true));
    if !is_stale {
        return Ok(false);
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

async fn navigate_first_tab(connection: &mut Connection, url: &str) -> Result<()> {
    let reply = connection
        .request(json!({ "to": ROOT_ACTOR, "type": "listTabs" }))
        .await?;
    let tab = text_at(&reply, "/tabs/0/actor")?;
    let navigate = json!({ "to": tab, "type": "navigateTo", "url": url, "waitForLoad": false });
    connection.request(navigate).await?;
    Ok(())
}

impl RdpClient {
    /// A client for the debugger server on `port`.
    pub fn new(port: Port, extension_directory: PathBuf) -> Self {
        Self {
            port,
            extension_directory,
            hot: Arc::default(),
            resume: Arc::default(),
            themes: None,
        }
    }

    /// Takes every rebuild of this theme as a theme of its own, copied into `stages`.
    #[must_use]
    pub fn switching_themes(mut self, stages: Stages) -> Self {
        self.themes = Some(Arc::new(stages));
        self
    }

    /// Installs the unpacked extension at `addon_path`, a path as the browser's own file system
    /// names it, as a temporary add-on; an installed one with the same id is replaced. Returns its
    /// id.
    pub async fn install_temporary_addon(&self, addon_path: &str) -> Result<String> {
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
        text_at(&reply, "/addon/id")
    }

    /// Takes the browser's first tab to `url`. Firefox shows its own page at `about:newtab`
    /// whatever the extension overrides it with, so the override of `loaded` opens by its address.
    pub async fn open_in_first_tab(&self, url: &str, loaded: &PageRefresh) -> Result<()> {
        let mut connection = Connection::open(self.port).await?;
        let overriding = loaded.new_tab_page().filter(|_| url == NEW_TAB_URL);
        let origin = match overriding {
            Some(_page) => extension_origin(&mut connection).await?,
            None => None,
        };
        let url = match origin.zip(overriding) {
            Some((origin, page)) => format!("{origin}{}", page.trim_start_matches('/')),
            None => url.to_owned(),
        };
        // A just launched Firefox may still replace its first tab, which destroys the listed one
        for _ in 1..FIRST_TAB_ATTEMPTS {
            let Err(error) = navigate_first_tab(&mut connection, &url).await else {
                return Ok(());
            };
            tracing::debug!("the first tab was not navigated yet: {error}");
            sleep(FIRST_TAB_DELAY).await;
        }
        navigate_first_tab(&mut connection, &url).await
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

    /// A reinstall starts every content script in the open tabs.
    fn is_reload_restarting_scripts(&self) -> bool {
        true
    }

    fn swap_background(
        &self,
        _background: &Script,
        _swap: &SwapSettings,
    ) -> impl Future<Output = Result<bool>> + Send {
        ready(Ok(false))
    }

    /// Asks the add-on's background page, which a reinstall would end.
    async fn is_busy(&self, probe: &str) -> Result<bool> {
        let mut connection = Connection::open(self.port).await?;
        let Some(console) = background_console(&mut connection).await? else {
            return Ok(false);
        };
        let reply = evaluate_awaited(&mut connection, &console, probe).await?;
        Ok(reply.get("result") == Some(&Value::Bool(true)))
    }

    fn redraw_icon(&self) -> impl Future<Output = Result<bool>> + Send {
        ready(Ok(false))
    }

    /// Installing an installed temporary add-on again is how Firefox reloads it.
    async fn reload_extension(&self, loaded: &PageRefresh) -> Result<usize> {
        self.write_hot_scripts()?;
        let directory = self.extension_directory.to_string_lossy();
        let install = async { self.install_temporary_addon(&directory).await.map(drop) };
        self.reinstall(loaded, install).await
    }

    fn publish_build(&self) -> impl Future<Output = Result<()>> + Send {
        ready(self.write_hot_scripts())
    }

    /// Firefox applies a static theme as it installs it.
    async fn repaint_theme(&self, theme: &PageRefresh) -> Result<()> {
        match &self.themes {
            Some(stages) => self.switch_theme(stages).await,
            None => self.reload_extension(theme).await.map(drop),
        }
    }

    async fn refresh_pages(&self, refresh: &PageRefresh) -> Result<usize> {
        let mut connection = Connection::open(self.port).await?;
        let mut reached = 0;
        for (tab, url) in matching_tabs(&mut connection, refresh).await? {
            let refreshing = refresh_tab(&mut connection, &tab, refresh, &url);
            match timeout(PAGE_REFRESH_TIMEOUT, refreshing).await {
                Ok(Ok(is_swapped)) => reached += usize::from(is_swapped),
                Ok(Err(error)) => tracing::warn!("RDP refresh of a tab skipped: {error}"),
                Err(_elapsed) => tracing::warn!("a tab stopped answering"),
            }
        }
        let is_restyled = reached > 0 && !refresh.style_sheets.is_empty();
        if is_restyled {
            if let Err(error) = content_sheets::remove_replaced(&mut connection).await {
                tracing::warn!("the older stylesheets still apply: {error}");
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

    /// Written into the build as it is published, rather than served as a page asks.
    fn serve_hot_scripts(&self, scripts: ServedScripts) -> bool {
        self.hot.set(scripts).is_ok()
    }

    async fn refresh_extension_pages(&self, plan: &PagePlan) -> Result<usize> {
        let mut connection = Connection::open(self.port).await?;
        addon::refresh_extension_pages(&mut connection, plan).await
    }
}
