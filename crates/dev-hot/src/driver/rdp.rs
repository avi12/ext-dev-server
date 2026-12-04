//! Firefox's remote debugging protocol: the extension is installed as a temporary add-on (which
//! needs no automation flags) and each open page is evaluated into through its tab's web console.
//! One connection serves one operation and is dropped afterwards.

mod browser;
mod browser_driver;
mod carried;
mod documents;
mod lifecycle;
mod wire;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::time::sleep;

pub use self::browser::prefs::PrefValue;
use self::carried::resume::Resume;
use self::documents::addon::extension_origin;
use self::documents::isolated::{Handover, Hooked};
use self::documents::page_world::{hand_over, tab_console, top_frame};
use self::lifecycle::own_addon::expanded;
use self::wire::connection::Connection;
pub use self::wire::packet::{encode_packet, PacketDecoder};
use self::wire::replies::{
    ConsoleActor, Evaluation, EvaluationStarted, Header, Tab, TabActor, Tabs,
};
use crate::error::{Error, Result};
use crate::extension::pages::hot::ServedScripts;
use crate::extension::refresh::PageRefresh;
use crate::extension::stage::Stages;
use crate::types::Port;

/// The address of Firefox's new tab page.
const NEW_TAB_URL: &str = "about:newtab";
const ROOT_ACTOR: &str = "root";
/// Removes the stylesheet copies a document was handed.
const DROP_STYLE_COPIES: &str =
    r#"for (const copy of document.querySelectorAll("style[data-ext-dev-style]")) copy.remove()"#;
const EVALUATION_RESULT_TYPE: &str = "evaluationResult";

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
    isolated: Hooked,
    /// Where a theme's copies go, when the extension is one.
    themes: Option<Arc<Stages>>,
}

/// The result of `expression`: each evaluation replies at once with an id, and
/// later with its result as an event.
async fn evaluate(
    connection: &Connection,
    console: &ConsoleActor,
    expression: &str,
) -> Result<Evaluation> {
    let evaluation =
        json!({ "to": console, "type": "evaluateJSAsync", "text": expanded(expression) });
    evaluation_result(connection, evaluation).await
}

/// What the promise `expression` resolves to: the console awaits it as it
/// does a top-level `await`, and answers how it settled.
async fn evaluate_awaited(
    connection: &Connection,
    console: &ConsoleActor,
    expression: &str,
) -> Result<Evaluation> {
    let evaluation = json!({
        "to": console,
        "type": "evaluateJSAsync",
        "text": expanded(expression),
        "mapped": { "await": true },
    });
    evaluation_result(connection, evaluation).await
}

/// What `expression` resolves to in `console`, which hands an object back as a grip: the value
/// crosses as JSON text instead.
async fn evaluate_json(
    connection: &Connection,
    console: &ConsoleActor,
    expression: &str,
) -> Result<Value> {
    let text = format!("(async () => JSON.stringify(await ({expression})) ?? \"null\")()");
    let evaluated = evaluate_awaited(connection, console, &text)
        .await?
        .checked()?;
    let json = evaluated
        .text()
        .ok_or_else(|| Error::Protocol("an evaluation answered no JSON".to_owned()))?;
    Ok(serde_json::from_str(json)?)
}

async fn evaluation_result(connection: &Connection, evaluation: Value) -> Result<Evaluation> {
    let EvaluationStarted { result_id } = connection.query(evaluation).await?;
    let result = connection
        .wait_for(|packet| is_result_of(packet, &result_id))
        .await?;
    Ok(serde_json::from_value(result)?)
}

/// Whether `packet` is the event carrying the result of the evaluation `result_id`.
fn is_result_of(packet: &Value, result_id: &str) -> bool {
    let header = Header::read(packet);
    header.kind == Some(EVALUATION_RESULT_TYPE) && header.result_id == Some(result_id)
}

/// A tab's web console evaluates in the page's own context regardless of the page's CSP. Tells
/// whether the tab lacked the scripts and was handed them, or was reloaded for a rebuilt script
/// that is never swapped.
async fn refresh_tab(
    connection: &Connection,
    tab: &TabActor,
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
    if !stale.is_true() {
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

async fn navigate_first_tab(connection: &Connection, url: &str) -> Result<()> {
    let Tabs { tabs } = connection
        .query(json!({ "to": ROOT_ACTOR, "type": "listTabs" }))
        .await?;
    let Some(Tab { actor: tab, .. }) = tabs.into_iter().next() else {
        return Err(Error::Protocol("no tab is open".to_owned()));
    };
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
            isolated: Hooked::default(),
            themes: None,
        }
    }

    /// Takes every rebuild of this theme as a theme of its own, copied into `stages`.
    #[must_use]
    pub fn switching_themes(mut self, stages: Stages) -> Self {
        self.themes = Some(Arc::new(stages));
        self
    }

    /// Takes the browser's first tab to `url`. Firefox shows its own page at `about:newtab`
    /// whatever the extension overrides it with, so the override of `loaded` opens by its address.
    pub async fn open_in_first_tab(&self, url: &str, loaded: &PageRefresh) -> Result<()> {
        let connection = Connection::open(self.port).await?;
        let overriding = loaded.new_tab_page().filter(|_| url == NEW_TAB_URL);
        let origin = match overriding {
            Some(_page) => extension_origin(&connection).await?,
            None => None,
        };
        let url = match origin.zip(overriding) {
            Some((origin, page)) => format!("{origin}{}", page.trim_start_matches('/')),
            None => url.to_owned(),
        };
        // A just launched Firefox may still replace its first tab, which destroys the listed one
        for _ in 1..FIRST_TAB_ATTEMPTS {
            let Err(error) = navigate_first_tab(&connection, &url).await else {
                return Ok(());
            };
            tracing::debug!("the first tab was not navigated yet: {error}");
            sleep(FIRST_TAB_DELAY).await;
        }
        navigate_first_tab(&connection, &url).await
    }

    /// The first half of the swap of the content scripts' own worlds, when the build has any.
    async fn start_isolated<'refresh>(
        &self,
        connection: &Connection,
        refresh: &'refresh PageRefresh,
    ) -> Option<Handover<'refresh>> {
        if refresh.isolated_scripts.is_empty() {
            return None;
        }
        let starting = async {
            self.isolated.load(connection, refresh, false).await?;
            Handover::start(connection, refresh).await
        };
        match starting.await {
            Ok(handover) => Some(handover),
            Err(error) => {
                tracing::warn!("the content scripts were not swapped: {error}");
                None
            }
        }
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
