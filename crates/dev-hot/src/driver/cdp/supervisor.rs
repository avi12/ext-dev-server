//! The browser-wide connection that keeps every frame running the content scripts it should, the
//! way the browser decides it, without reloading anything:
//!
//! - Every page, frame and the extension's background worker is held as it starts until it is set
//!   up. After a swap, each extension script is paused before it runs, the latest build runs in the
//!   paused frame and the loaded one is aborted (`starts`), so the swapped scripts run at the loaded
//!   ones' exact moment, `document_start` included.
//! - Frames the extension can't reach (cut off by a reload, or granted host access after they
//!   loaded) get the browser's own isolated world, made over the protocol, whose extension APIs are
//!   relayed to the background (`relay`).
//! - Whenever the loaded build or the extension's host access changes, every open frame is brought
//!   in line: scripts it should no longer run are stopped and those it should run are started
//!   (`reconcile`).
//!
//! Nothing polls: the connection only reacts to the browser's events and the client's commands.

mod hold;
mod reconcile;
mod relay;
mod requests;
mod starts;
mod wire;
mod worker;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

pub(super) use self::hold::hold;
pub use self::hold::LoadHold;
use self::requests::intercept;
use self::wire::connection::{Connection, Event};
use self::wire::events::on_event;
use self::wire::protocol::Paused;
use crate::continuity::resume::{Cache, RestartSettings};
use crate::driver::cdp::{access::http, Endpoint, ExtensionLoader};
use crate::error::{Error, Result};
use crate::extension::content_scripts::{ContentScriptEntry, HostAccess};
use crate::extension::pages::hot::ServedScripts;
use crate::extension::refresh::PageRefresh;

/// The latest swapped build, or nothing while the loaded one is current.
pub type Swapped = Option<Arc<PageRefresh>>;

/// What the client tells the supervisor.
#[derive(Debug)]
pub enum Command {
    /// The build swapped in since the extension loaded, or none.
    Swapped(Swapped),
    /// The extension was loaded again with this build.
    Reloaded(Arc<PageRefresh>),
    /// This build is about to be loaded.
    Reloading(Arc<PageRefresh>),
    /// Serve these scripts in place of the hot pages' built entry scripts.
    ServeHot(ServedScripts),
    /// Answer with the content scripts the extension registered at runtime, as last read.
    Registered(oneshot::Sender<Vec<ContentScriptEntry>>),
    /// Evaluate an expression in the background, starting it when it sleeps, and answer with its
    /// value.
    InBackground {
        /// The expression, whose promise is waited on.
        expression: String,
        /// Where the value goes.
        reply: oneshot::Sender<Result<Value>>,
    },
    /// The dev server stops: take the relayed worlds out, and answer with how many there were.
    Release(oneshot::Sender<usize>),
}

const VERSION_PATH: &str = "/json/version";
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowserVersion {
    web_socket_debugger_url: String,
}

/// The extension being supervised.
#[derive(Debug, Clone)]
pub(super) struct Extension {
    pub(super) id: String,
    /// `chrome-extension://<id>/`, where its files are served from.
    pub(super) origin: String,
    /// Also the name of its isolated worlds.
    pub(super) name: String,
}

/// A frame whose extension APIs are relayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Relay {
    pub(super) session: String,
    pub(super) frame_id: String,
    pub(super) context_id: u64,
    /// The browser's id of its tab, when it could be told.
    pub(super) tab_id: Option<i64>,
    /// Whether it is its tab's top frame.
    pub(super) is_top: bool,
}

impl Relay {
    /// Names the relayed world across the background and the dev server.
    pub(super) fn key(&self) -> String {
        format!("{}/{}", self.session, self.context_id)
    }
}

/// A breakpoint on a starting script's first statement, waiting to be hit.
struct Armed {
    breakpoint: String,
    hit: oneshot::Sender<Paused>,
}

#[derive(Default)]
struct State {
    swapped: Swapped,
    loaded: Arc<PageRefresh>,
    access: HostAccess,
    /// The content scripts the extension registered at runtime, as last read.
    registered: Vec<ContentScriptEntry>,
    /// The background's script, as the manifest of the loaded build names it.
    background: Option<String>,
    /// Page and frame sessions, by session, with their target ids.
    documents: HashMap<String, String>,
    worker: Option<String>,
    is_worker_ready: bool,
    worker_waiters: Vec<oneshot::Sender<String>>,
    armed: HashMap<String, Armed>,
    relays: Vec<Relay>,
    /// The session each frame in a process of its own was attached from.
    parents: HashMap<String, String>,
    /// The browser's tab id of each page session, once a relayed world asked for it.
    tab_ids: HashMap<String, i64>,
    /// The events relayed worlds listen to.
    events: BTreeSet<String>,
    /// Contexts whose scripts the dev server stopped, by session.
    stopped: HashSet<(String, u64)>,
    is_instrumented: bool,
    /// The hot pages' scripts, once there are any.
    hot: Option<ServedScripts>,
    /// The background build the extension was last reloaded for.
    reloaded_for: Option<String>,
    /// Whether that reload's background has yet to start.
    is_reload_pending: bool,
}

/// What every task of the supervisor shares.
pub(super) struct Shared {
    connection: Arc<Connection>,
    endpoint: Endpoint,
    extension: Extension,
    state: Mutex<State>,
    /// Loads the extension again over the debugging pipe.
    loader: ExtensionLoader,
    /// The downloads carried across reloads, when the project names any.
    resume: Option<Cache>,
    /// The jobs started again after a reload, whose requests the background records.
    restart: RestartSettings,
    /// One reconciliation at a time.
    reconciling: tokio::sync::Mutex<()>,
    /// One tab id lookup at a time: each takes an id no other tab has taken.
    looking_up_tab: tokio::sync::Mutex<()>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `url` is the script the extension's manifest names as its background.
    fn is_background_url(&self, url: &str) -> bool {
        let file = url.strip_prefix(&self.extension.origin);
        file.is_some() && file == self.state().background.as_deref()
    }

    fn notify(&self, session: &str, method: &str, parameters: &Value) {
        self.connection.notify(Some(session), method, parameters);
    }

    async fn call(&self, session: &str, method: &str, parameters: Value) -> Result<Value> {
        self.connection
            .call(Some(session), method, parameters)
            .await
    }

    fn resume(&self, session: &str) {
        self.notify(session, "Debugger.resume", &json!({}));
    }

    /// Starts or stops pausing before the scripts of one session.
    fn instrument(&self, session: &str, is_on: bool) {
        if is_on {
            self.notify(session, "Debugger.enable", &json!({}));
            // Pausing before mapped scripts alone spares a page's other scripts, but never
            // pauses a build that ships no source maps
            let instrumentation = if self.state().loaded.is_source_mapped() {
                "beforeScriptWithSourceMapExecution"
            } else {
                "beforeScriptExecution"
            };
            let breakpoint = json!({ "instrumentation": instrumentation });
            self.notify(
                session,
                "Debugger.setInstrumentationBreakpoint",
                &breakpoint,
            );
            return;
        }
        self.notify(session, "Debugger.disable", &json!({}));
    }
}

fn on_command(shared: &Arc<Shared>, command: Command) {
    match command {
        Command::Swapped(swapped) => {
            let is_on = swapped.is_some();
            let sessions: Vec<String> = {
                let mut state = shared.state();
                state.swapped = swapped;
                // A newer swapped build is read as each script pauses, so only a switch matters
                let is_same_switch = state.is_instrumented == is_on;
                if is_same_switch {
                    return;
                }
                state.is_instrumented = is_on;
                state.documents.keys().cloned().collect()
            };
            for session in sessions {
                shared.instrument(&session, is_on);
            }
        }
        Command::Reloaded(loaded) => {
            {
                let mut state = shared.state();
                state.loaded = Arc::clone(&loaded);
                state.swapped = None;
            }
            tokio::spawn(reconcile::run(
                Arc::clone(shared),
                "the extension reloaded",
                Some(loaded),
            ));
        }
        Command::Reloading(incoming) => {
            let mut state = shared.state();
            if let Some(background) = &incoming.background {
                state.background = Some(background.file.clone());
            }
            // Its background starts before the reload is told as over, and is not a stale one
            state.loaded = incoming;
            state.swapped = None;
        }
        Command::Registered(reply) => {
            reply.send(shared.state().registered.clone()).ok();
        }
        Command::Release(reply) => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                let _one_at_a_time = shared.reconciling.lock().await;
                reply.send(reconcile::tear_down(&shared).await).ok();
            });
        }
        Command::InBackground { expression, reply } => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                let outcome = relay::in_worker(&shared, &expression).await;
                let value = outcome.and_then(|evaluated| evaluated.map_err(Error::Protocol));
                reply.send(value).ok();
            });
        }
        Command::ServeHot(scripts) => {
            shared.state().hot = Some(scripts);
            intercept::enable(shared);
        }
    }
}

async fn run(
    shared: Arc<Shared>,
    mut events: mpsc::UnboundedReceiver<Event>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) {
    // Brings frames the extension couldn't reach at launch in line, and learns its host access
    tokio::spawn(reconcile::run(
        Arc::clone(&shared),
        "the dev server started",
        None,
    ));
    loop {
        tokio::select! {
            command = commands.recv() => {
                // The client was dropped: the dev server is stopping
                let Some(command) = command else {
                    return;
                };
                on_command(&shared, command);
            }
            event = events.recv() => {
                let Some(event) = event else {
                    return;
                };
                if let Err(error) = on_event(&shared, event) {
                    tracing::debug!("a browser event was skipped: {error}");
                }
            }
        }
    }
}

/// Where the extension `id` serves its files from.
pub(super) fn origin_of(id: &str) -> String {
    format!("chrome-extension://{id}/")
}

/// Where the browser listening on `endpoint` takes a session for the whole browser.
pub(super) async fn browser_address(endpoint: &Endpoint) -> Result<String> {
    let version = http::get(endpoint, VERSION_PATH).await?;
    let BrowserVersion {
        web_socket_debugger_url,
    } = serde_json::from_str(&version)?;
    Ok(web_socket_debugger_url)
}

/// Starts supervising the browser `hold` waits on for the extension `id` named `name`, which the
/// browser loaded as `loaded`. It runs until the returned sender is dropped or the browser goes
/// away.
pub(super) fn spawn(
    hold: LoadHold,
    id: &str,
    name: &str,
    loaded: Arc<PageRefresh>,
    extension_loader: ExtensionLoader,
) -> mpsc::UnboundedSender<Command> {
    let LoadHold {
        endpoint,
        connection,
        events,
        resume,
        restart,
    } = hold;
    let shared = Arc::new(Shared {
        connection,
        endpoint,
        extension: Extension {
            id: id.to_owned(),
            origin: origin_of(id),
            name: name.to_owned(),
        },
        state: Mutex::new(State {
            background: loaded
                .background
                .as_ref()
                .map(|background| background.file.clone()),
            loaded,
            ..State::default()
        }),
        loader: extension_loader,
        restart,
        resume,
        reconciling: tokio::sync::Mutex::new(()),
        looking_up_tab: tokio::sync::Mutex::new(()),
    });
    let (sender, commands) = mpsc::unbounded_channel();
    tokio::spawn(run(shared, events, commands));
    sender
}
