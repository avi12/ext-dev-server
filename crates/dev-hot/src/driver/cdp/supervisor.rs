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

mod connection;
mod hot;
mod protocol;
mod reconcile;
mod relay;
mod starts;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

use self::connection::{Connection, Event};
use self::protocol::{
    AttachedToTarget, BindingCalled, DetachedFromTarget, Paused, ATTACHED_EVENT, BINDING_EVENT,
    DETACHED_EVENT, PAUSED_EVENT, REQUEST_PAUSED_EVENT,
};
use crate::content_scripts::{ContentScriptEntry, HostAccess, World};
use crate::driver::cdp::http;
use crate::driver::ledger;
use crate::error::{Error, Result};
use crate::pages::hot::ServedScripts;
use crate::refresh::PageRefresh;
use crate::types::Port;

/// The latest swapped build, or nothing while the loaded one is current.
pub type Swapped = Option<Arc<PageRefresh>>;

/// What the client tells the supervisor.
#[derive(Debug)]
pub enum Command {
    /// The build swapped in since the extension loaded, or none.
    Swapped(Swapped),
    /// The extension was loaded again with this build.
    Reloaded(Arc<PageRefresh>),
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
}

const VERSION_PATH: &str = "/json/version";
const PAGE_TARGET: &str = "page";
const FRAME_TARGET: &str = "iframe";
const WORKER_TARGET: &str = "service_worker";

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
    /// Page and frame sessions, by session, with their target ids.
    documents: HashMap<String, String>,
    worker: Option<String>,
    is_worker_ready: bool,
    worker_waiters: Vec<oneshot::Sender<String>>,
    armed: HashMap<String, Armed>,
    relays: Vec<Relay>,
    /// The events relayed worlds listen to.
    events: BTreeSet<String>,
    /// Contexts whose scripts the dev server stopped, by session.
    stopped: HashSet<(String, u64)>,
    is_instrumented: bool,
    /// The hot pages' scripts, once there are any.
    hot: Option<ServedScripts>,
}

/// What every task of the supervisor shares.
pub(super) struct Shared {
    connection: Arc<Connection>,
    port: Port,
    extension: Extension,
    state: Mutex<State>,
    /// One reconciliation at a time.
    reconciling: tokio::sync::Mutex<()>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify(&self, session: &str, method: &str, params: &Value) {
        self.connection.notify(Some(session), method, params);
    }

    async fn call(&self, session: &str, method: &str, params: Value) -> Result<Value> {
        self.connection.call(Some(session), method, params).await
    }

    fn resume(&self, session: &str) {
        self.notify(session, "Debugger.resume", &json!({}));
    }

    /// Starts or stops pausing before the scripts of one session.
    fn instrument(&self, session: &str, is_on: bool) {
        if is_on {
            self.notify(session, "Debugger.enable", &json!({}));
            let breakpoint = json!({ "instrumentation": "beforeScriptWithSourceMapExecution" });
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

fn auto_attach_params() -> Value {
    json!({
        "autoAttach": true,
        "waitForDebuggerOnStart": true,
        "flatten": true,
        "filter": [{ "type": PAGE_TARGET }, { "type": FRAME_TARGET }, { "type": WORKER_TARGET }],
    })
}

/// Has every document of a page or frame keep a ledger in its own world from its first script on,
/// so the extension's copies there are known from the start.
fn keep_page_ledger(shared: &Shared, session: &str, loaded: &PageRefresh) {
    let origin = Some(shared.extension.origin.as_str());
    let source = match ledger::install(origin, World::Main, &loaded.swap.restored_globals) {
        Ok(source) => source,
        Err(error) => {
            tracing::warn!("a page was left without a ledger: {error}");
            return;
        }
    };
    // The page agent injects the script into new documents only while it is enabled
    shared.notify(session, "Page.enable", &json!({}));
    let script = json!({ "source": source, "runImmediately": true });
    shared.notify(session, "Page.addScriptToEvaluateOnNewDocument", &script);
}

fn on_attached(shared: &Shared, event: AttachedToTarget) {
    let AttachedToTarget {
        session_id: session,
        target_info,
        waiting_for_debugger,
    } = event;
    let is_document = target_info.kind == PAGE_TARGET || target_info.kind == FRAME_TARGET;
    let is_own_worker = target_info.kind == WORKER_TARGET
        && target_info.url.starts_with(&shared.extension.origin)
        && target_info.url.ends_with(starts::BACKGROUND_PATH);
    if is_document {
        // Frames in another process are targets of their own
        shared.notify(&session, "Target.setAutoAttach", &auto_attach_params());
        let is_extension_page = target_info.url.starts_with(&shared.extension.origin);
        let (is_instrumented, loaded, is_hot) = {
            let mut state = shared.state();
            state
                .documents
                .insert(session.clone(), target_info.target_id);
            (
                state.is_instrumented,
                Arc::clone(&state.loaded),
                state.hot.is_some(),
            )
        };
        if is_instrumented {
            shared.instrument(&session, true);
        }
        if loaded.swap.is_ledger_kept() && !is_extension_page {
            keep_page_ledger(shared, &session, &loaded);
        }
        if is_hot {
            hot::intercept(shared, &session);
        }
    }
    if is_own_worker {
        // The worker always pauses as it starts, so the relayed events are followed in its first
        // turn and it wakes for them
        shared.notify(
            &session,
            "Runtime.addBinding",
            &json!({ "name": relay::WORKER_BINDING }),
        );
        shared.instrument(&session, true);
        shared.state().worker = Some(session.clone());
        // A worker that is starting can't be called into until its script has set up `chrome`
        if !waiting_for_debugger {
            worker_ready(shared, &session);
        }
    }
    shared.notify(&session, "Runtime.runIfWaitingForDebugger", &json!({}));
}

/// The background's script is running: whoever waited for it may call into it.
pub(super) fn worker_ready(shared: &Shared, session: &str) {
    let waiters = {
        let mut state = shared.state();
        if state.worker.as_deref() != Some(session) {
            return;
        }
        state.is_worker_ready = true;
        std::mem::take(&mut state.worker_waiters)
    };
    for waiter in waiters {
        waiter.send(session.to_owned()).ok();
    }
}

fn on_detached(shared: &Shared, event: &DetachedFromTarget) {
    let mut state = shared.state();
    let session = &event.session_id;
    state.documents.remove(session);
    state.armed.remove(session);
    state.relays.retain(|relay| relay.session != *session);
    state.stopped.retain(|(stopped, _)| stopped != session);
    if state.worker.as_ref() == Some(session) {
        state.worker = None;
        state.is_worker_ready = false;
    }
}

/// A pause either hits a breakpoint a starting script waits on, or is a new one.
fn on_paused(shared: &Arc<Shared>, session: String, paused: Paused) {
    let armed = shared.state().armed.remove(&session);
    if let Some(armed) = armed {
        if paused.hit_breakpoints.contains(&armed.breakpoint) {
            armed.hit.send(paused).ok();
            return;
        }
        // Another script paused first; the breakpoint still waits for its own
        shared.state().armed.insert(session.clone(), armed);
        shared.resume(&session);
        return;
    }
    tokio::spawn(starts::on_paused(Arc::clone(shared), session, paused));
}

fn on_event(shared: &Arc<Shared>, event: Event) -> Result<()> {
    let Event {
        session,
        method,
        params,
    } = event;
    match method.as_str() {
        ATTACHED_EVENT => on_attached(shared, serde_json::from_value(params)?),
        DETACHED_EVENT => on_detached(shared, &serde_json::from_value(params)?),
        PAUSED_EVENT => on_paused(
            shared,
            session.unwrap_or_default(),
            serde_json::from_value(params)?,
        ),
        REQUEST_PAUSED_EVENT => {
            let paused = serde_json::from_value(params)?;
            let session = session.unwrap_or_default();
            tokio::spawn(hot::on_request_paused(Arc::clone(shared), session, paused));
        }
        BINDING_EVENT => {
            let called: BindingCalled = serde_json::from_value(params)?;
            relay::on_binding_called(shared, &session.unwrap_or_default(), called);
        }
        _ => {}
    }
    Ok(())
}

fn on_command(shared: &Arc<Shared>, command: Command) {
    match command {
        Command::Swapped(swapped) => {
            let is_on = swapped.is_some();
            let sessions: Vec<String> = {
                let mut state = shared.state();
                state.swapped = swapped;
                // A newer swapped build is read as each script pauses, so only a switch matters
                if state.is_instrumented == is_on {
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
                state.loaded = loaded;
                state.swapped = None;
            }
            tokio::spawn(reconcile::run(Arc::clone(shared), "the extension reloaded"));
        }
        Command::Registered(reply) => {
            reply.send(shared.state().registered.clone()).ok();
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
            let sessions: Vec<String> = {
                let mut state = shared.state();
                state.hot = Some(scripts);
                state.documents.keys().cloned().collect()
            };
            for session in sessions {
                hot::intercept(shared, &session);
            }
        }
    }
}

async fn run(
    shared: Arc<Shared>,
    mut events: mpsc::UnboundedReceiver<Event>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) {
    let attach = shared
        .connection
        .call(None, "Target.setAutoAttach", auto_attach_params())
        .await;
    if let Err(error) = attach {
        tracing::warn!("the load supervisor could not attach to the browser: {error}");
        return;
    }
    // Brings frames the extension couldn't reach at launch in line, and learns its host access
    tokio::spawn(reconcile::run(
        Arc::clone(&shared),
        "the dev server started",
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

/// Starts supervising the browser on `port` for the extension `id` named `name`, which the browser
/// loaded as `loaded`. It runs until the returned sender is dropped or the browser goes away.
pub async fn spawn(
    port: Port,
    id: &str,
    name: &str,
    loaded: Arc<PageRefresh>,
) -> Result<mpsc::UnboundedSender<Command>> {
    let version = http::get(port, VERSION_PATH).await?;
    let BrowserVersion {
        web_socket_debugger_url,
    } = serde_json::from_str(&version)?;
    let (connection, events) = Connection::open(&web_socket_debugger_url).await?;
    let shared = Arc::new(Shared {
        connection,
        port,
        extension: Extension {
            id: id.to_owned(),
            origin: origin_of(id),
            name: name.to_owned(),
        },
        state: Mutex::new(State {
            loaded,
            ..State::default()
        }),
        reconciling: tokio::sync::Mutex::new(()),
    });
    let (sender, commands) = mpsc::unbounded_channel();
    tokio::spawn(run(shared, events, commands));
    Ok(sender)
}
