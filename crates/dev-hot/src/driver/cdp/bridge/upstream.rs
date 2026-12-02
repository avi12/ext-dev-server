//! The one connection to the browser, shared by the bridge's own commands and by every client of
//! the bridge. Each client gets a session of its own (`root`), which reads as its whole socket.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use crate::driver::net::within;
use crate::error::{Error, Result};

/// The browser holds the handshake until its user allows the connection.
const ALLOW_TIMEOUT: Duration = Duration::from_secs(120);
/// A held response's whole body arrives as one message.
pub(super) const MAX_MESSAGE_BYTES: usize = 256 * 1024 * 1024;

const ID_FIELD: &str = "id";
const METHOD: &str = "method";
const PARAMETERS: &str = "params";
const SESSION: &str = "sessionId";
const ERROR: &str = "error";
const ATTACHED_EVENT: &str = "Target.attachedToTarget";
const DETACHED_EVENT: &str = "Target.detachedFromTarget";

/// Where a client's messages go.
pub(super) type Outbox = mpsc::UnboundedSender<String>;

/// A client of the bridge, as the sessions it owns know it.
#[derive(Debug, Clone)]
pub(super) struct Client {
    outbox: Outbox,
    root: Arc<str>,
}

impl Client {
    /// Hands `message` to the client, its root session unnamed as on a socket of its own.
    fn deliver(&self, mut message: Map<String, Value>) {
        let is_root = message.get(SESSION).and_then(Value::as_str) == Some(&*self.root);
        if is_root {
            message.remove(SESSION);
        }
        self.outbox.send(Value::Object(message).to_string()).ok();
    }
}

enum Waiter {
    Own(oneshot::Sender<Map<String, Value>>),
    Client { client: Client, id: Value },
}

#[derive(Default)]
struct Routes {
    last_id: u64,
    pending: HashMap<u64, Waiter>,
    /// The client each session's events go to.
    sessions: HashMap<String, Client>,
}

impl Routes {
    /// Hands one of the browser's messages to whoever it is for.
    fn route(&mut self, mut message: Map<String, Value>) {
        if let Some(id) = message.get(ID_FIELD).and_then(Value::as_u64) {
            match self.pending.remove(&id) {
                Some(Waiter::Own(waiter)) => {
                    waiter.send(message).ok();
                }
                Some(Waiter::Client { client, id }) => {
                    message.insert(ID_FIELD.to_owned(), id);
                    client.deliver(message);
                }
                None => {}
            }
            return;
        }
        let session = message.get(SESSION).and_then(Value::as_str);
        let Some(client) = session.and_then(|name| self.sessions.get(name)).cloned() else {
            return;
        };
        let method = message.get(METHOD).and_then(Value::as_str);
        let child = message
            .get(PARAMETERS)
            .and_then(|parameters| parameters.get(SESSION))
            .and_then(Value::as_str)
            .map(str::to_owned);
        match (method, child) {
            (Some(ATTACHED_EVENT), Some(child)) => {
                self.sessions.insert(child, client.clone());
            }
            (Some(DETACHED_EVENT), Some(child)) => {
                self.sessions.remove(&child);
            }
            _ => {}
        }
        client.deliver(message);
    }
}

/// The browser connection.
pub(super) struct Upstream {
    outgoing: mpsc::UnboundedSender<Message>,
    routes: Mutex<Routes>,
    gone: CancellationToken,
}

impl std::fmt::Debug for Upstream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Upstream").finish_non_exhaustive()
    }
}

fn disconnected() -> Error {
    Error::Protocol("the browser connection is closed".to_owned())
}

impl Upstream {
    pub(super) async fn open(url: &str) -> Result<Arc<Self>> {
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let (socket, _response) = within(
            ALLOW_TIMEOUT,
            "the browser to allow the debugging connection",
            connect_async_with_config(url, Some(config), false),
        )
        .await?;
        let (mut sink, mut stream) = socket.split();
        let (outgoing, mut queued) = mpsc::unbounded_channel::<Message>();
        let upstream = Arc::new(Self {
            outgoing,
            routes: Mutex::default(),
            gone: CancellationToken::new(),
        });
        let gone = upstream.gone.clone();
        tokio::spawn(async move {
            while let Some(message) = queued.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
            gone.cancel();
        });
        let routed = Arc::downgrade(&upstream);
        let gone = upstream.gone.clone();
        tokio::spawn(async move {
            loop {
                let message = tokio::select! {
                    () = gone.cancelled() => break,
                    message = stream.next() => message,
                };
                let (Some(Ok(message)), Some(upstream)) = (message, routed.upgrade()) else {
                    break;
                };
                let Message::Text(text) = message else {
                    continue;
                };
                match serde_json::from_str(text.as_str()) {
                    Ok(message) => upstream.routes().route(message),
                    Err(error) => tracing::debug!("an unreadable CDP message was skipped: {error}"),
                }
            }
            // Every waiter and client learns the browser is gone
            if let Some(upstream) = routed.upgrade() {
                *upstream.routes() = Routes::default();
            }
            gone.cancel();
        });
        Ok(upstream)
    }

    fn routes(&self) -> MutexGuard<'_, Routes> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) async fn closed(&self) {
        self.gone.cancelled().await;
    }

    fn post(&self, waiter: Waiter, mut message: Map<String, Value>) -> Result<()> {
        let id = {
            let mut routes = self.routes();
            routes.last_id += 1;
            let id = routes.last_id;
            routes.pending.insert(id, waiter);
            id
        };
        message.insert(ID_FIELD.to_owned(), json!(id));
        let text = Value::Object(message).to_string();
        self.outgoing
            .send(Message::text(text))
            .map_err(|_closed| disconnected())
    }

    /// A command's result, however long the browser takes over it.
    pub(super) async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        parameters: Value,
    ) -> Result<Value> {
        let (waiter, reply) = oneshot::channel();
        let mut message = Map::new();
        message.insert(METHOD.to_owned(), json!(method));
        message.insert(PARAMETERS.to_owned(), parameters);
        if let Some(session) = session {
            message.insert(SESSION.to_owned(), json!(session));
        }
        self.post(Waiter::Own(waiter), message)?;
        let mut reply = reply.await.map_err(|_dropped| disconnected())?;
        if let Some(error) = reply.remove(ERROR) {
            return Err(Error::Protocol(format!("CDP error: {error}")));
        }
        Ok(reply.remove("result").unwrap_or_default())
    }

    /// The session a command such as `Target.attachToTarget` answers with.
    pub(super) async fn attach(&self, method: &str, parameters: Value) -> Result<String> {
        let reply = self.call(None, method, parameters).await?;
        reply
            .get(SESSION)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| Error::Protocol(format!("{method} named no session")))
    }

    /// Makes `root` and every session attached under it the client behind `outbox`.
    pub(super) fn connect(&self, root: &str, outbox: Outbox) -> Client {
        let client = Client {
            outbox,
            root: root.into(),
        };
        self.routes()
            .sessions
            .insert(root.to_owned(), client.clone());
        client
    }

    /// Sends one of the client's own messages, to its root session when it names none.
    pub(super) fn forward(&self, client: &Client, text: &str) -> Result<()> {
        let mut message: Map<String, Value> = serde_json::from_str(text)?;
        let id = message.remove(ID_FIELD).unwrap_or_default();
        message
            .entry(SESSION)
            .or_insert_with(|| json!(&*client.root));
        let waiter = Waiter::Client {
            client: client.clone(),
            id,
        };
        self.post(waiter, message)
    }

    /// Detaches the client's root session, which lets go of everything it held.
    pub(super) async fn disconnect(&self, client: Client) {
        let root = Arc::clone(&client.root);
        self.routes()
            .sessions
            .retain(|_session, held| held.root != root);
        let parameters = json!({ "sessionId": &*root });
        if let Err(error) = self.call(None, "Target.detachFromTarget", parameters).await {
            tracing::debug!("a session was not detached: {error}");
        }
    }
}
