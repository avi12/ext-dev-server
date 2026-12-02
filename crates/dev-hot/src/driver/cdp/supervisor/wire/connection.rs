//! One WebSocket to the browser, shared by every task: each command awaits its own reply, and the
//! events (from the browser and every attached target) go to one receiver.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

use crate::driver::cdp::supervisor::wire::protocol::command;
use crate::driver::net::within;
use crate::error::{Error, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Long enough for a relayed extension call that wakes the background first.
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);
/// The largest message read: a held response's whole body arrives as one.
const MAX_MESSAGE_BYTES: usize = 256 * 1024 * 1024;

/// One event, and the target session it came from (none for the browser itself).
#[derive(Debug)]
pub(in crate::driver::cdp::supervisor) struct Event {
    pub(in crate::driver::cdp::supervisor) session: Option<String>,
    pub(in crate::driver::cdp::supervisor) method: String,
    pub(in crate::driver::cdp::supervisor) parameters: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    id: Option<u64>,
    result: Option<Value>,
    error: Option<Value>,
    method: Option<String>,
    #[serde(default, rename = "params")]
    parameters: Value,
    session_id: Option<String>,
}

type Waiters = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

/// The browser connection's sending side.
#[derive(Debug)]
pub(in crate::driver::cdp::supervisor) struct Connection {
    outgoing: mpsc::UnboundedSender<Message>,
    waiters: Waiters,
    next_id: AtomicU64,
    /// The task reading the socket, which ends with the connection so the browser sees it close.
    reader: AbortHandle,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

fn lock(
    waiters: &Waiters,
) -> std::sync::MutexGuard<'_, HashMap<u64, oneshot::Sender<Result<Value>>>> {
    waiters.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hands each reply to its waiter and each event to `events`, until the socket closes.
fn route(text: &str, waiters: &Waiters, events: &mpsc::UnboundedSender<Event>) -> Result<()> {
    let frame: Frame = serde_json::from_str(text)?;
    if let Some(id) = frame.id {
        let waiter = lock(waiters).remove(&id);
        let reply = match frame.error {
            Some(error) => Err(Error::Protocol(format!("CDP error: {error}"))),
            None => Ok(frame.result.unwrap_or_default()),
        };
        if let Some(waiter) = waiter {
            waiter.send(reply).ok();
        }
        return Ok(());
    }
    if let Some(method) = frame.method {
        let event = Event {
            session: frame.session_id,
            method,
            parameters: frame.parameters,
        };
        events.send(event).ok();
    }
    Ok(())
}

impl Connection {
    /// Connects to the browser's own WebSocket; returns the connection and its events, which end
    /// when the browser goes away.
    pub(in crate::driver::cdp::supervisor) async fn open(
        url: &str,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<Event>)> {
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let (socket, _response) = within(
            CONNECT_TIMEOUT,
            "the browser's CDP WebSocket",
            connect_async_with_config(url, Some(config), false),
        )
        .await?;
        let (mut sink, mut stream) = socket.split();
        let (outgoing, mut queued) = mpsc::unbounded_channel::<Message>();
        let (events, received) = mpsc::unbounded_channel();
        let waiters = Waiters::default();
        tokio::spawn(async move {
            while let Some(message) = queued.recv().await {
                if sink.send(message).await.is_err() {
                    return;
                }
            }
        });
        let routed = Arc::clone(&waiters);
        let reader = tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                if let Err(error) = route(text.as_str(), &routed, &events) {
                    tracing::debug!("an unreadable CDP message was skipped: {error}");
                }
            }
            // Every caller still waiting learns the browser is gone
            lock(&routed).clear();
        });
        let connection = Self {
            outgoing,
            waiters,
            next_id: AtomicU64::new(1),
            reader: reader.abort_handle(),
        };
        Ok((Arc::new(connection), received))
    }

    fn post(&self, id: u64, session: Option<&str>, method: &str, parameters: &Value) -> Result<()> {
        let text = command(id, method, parameters, session)?;
        self.outgoing
            .send(Message::text(text))
            .map_err(|_closed| Error::Protocol("the browser connection is closed".to_owned()))
    }

    /// Sends a command and waits for its result.
    pub(in crate::driver::cdp::supervisor) async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        parameters: Value,
    ) -> Result<Value> {
        self.call_within(REPLY_TIMEOUT, session, method, parameters)
            .await
    }

    /// Sends a command and waits for its result for as long as `limit`.
    pub(in crate::driver::cdp::supervisor) async fn call_within(
        &self,
        limit: Duration,
        session: Option<&str>,
        method: &str,
        parameters: Value,
    ) -> Result<Value> {
        let (waiter, reply) = oneshot::channel();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        // Registered before sending, so a fast reply always finds its waiter
        lock(&self.waiters).insert(id, waiter);
        if let Err(error) = self.post(id, session, method, &parameters) {
            lock(&self.waiters).remove(&id);
            return Err(error);
        }
        let closed = || Error::Protocol("the browser connection is closed".to_owned());
        let waiting = async { reply.await.map_err(|_dropped| closed()) };
        let outcome = within(limit, "a CDP reply", waiting).await;
        lock(&self.waiters).remove(&id);
        outcome?
    }

    /// Sends a command whose result nobody reads.
    pub(in crate::driver::cdp::supervisor) fn notify(
        &self,
        session: Option<&str>,
        method: &str,
        parameters: &Value,
    ) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Err(error) = self.post(id, session, method, parameters) {
            tracing::debug!("{method} was not sent: {error}");
        }
    }
}
