//! One RDP connection that many tasks use at once. A reader task files every packet into a bounded
//! inbox each waiter picks its own from, and a writer task sends whole packets, so a request that
//! is given up on never leaves half of one on the wire. A reply names only the actor it comes
//! from, so requests to one actor take turns while requests to different actors overlap.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::driver::net::{loopback, until, within};
use crate::driver::rdp::wire::packet::{encode_packet, PacketDecoder};
use crate::driver::rdp::wire::replies::Header;
use crate::driver::rdp::ROOT_ACTOR;
use crate::error::{Error, Result};
use crate::types::Port;

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const READ_CHUNK_BYTES: usize = 8192;
const MAX_QUEUED_PACKETS: usize = 512;
const CLOSED: &str = "the RDP socket closed";

/// The packets nobody has taken yet, and why no more will come.
#[derive(Debug, Default)]
struct Inbox {
    packets: VecDeque<Value>,
    failure: Option<String>,
}

type SharedInbox = Arc<Mutex<Inbox>>;

/// Each actor's turn: whoever holds it has the one request that actor has yet to answer.
type Turns = HashMap<String, Arc<tokio::sync::Mutex<()>>>;

/// One RDP connection: framing, a bounded inbox, request turns by actor and deadlines.
#[derive(Debug)]
pub(in crate::driver::rdp) struct Connection {
    inbox: SharedInbox,
    /// Ticks as packets arrive, and closes with the socket.
    arrivals: watch::Receiver<()>,
    outgoing: mpsc::UnboundedSender<Vec<u8>>,
    turns: Mutex<Turns>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

/// A poisoned lock still holds whole packets: nothing panics half way through filing one.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The actor a request goes to.
#[derive(Deserialize)]
struct Addressed<'packet> {
    to: &'packet str,
}

/// A reply comes from the actor the request went to and, unlike an event, carries no type.
fn is_reply_from(packet: &Value, actor: &str) -> bool {
    let header = Header::read(packet);
    header.from == Some(actor) && header.kind.is_none()
}

fn file(inbox: &Mutex<Inbox>, packets: Vec<Value>) {
    let mut inbox = locked(inbox);
    for packet in packets {
        let is_full = inbox.packets.len() >= MAX_QUEUED_PACKETS;
        if is_full {
            inbox.packets.pop_front();
        }
        inbox.packets.push_back(packet);
    }
}

/// Files what arrives until the socket closes or sends what is no packet. Dropping `arrived` on
/// the way out wakes every waiter.
async fn read_packets(mut stream: OwnedReadHalf, inbox: SharedInbox, arrived: watch::Sender<()>) {
    let mut decoder = PacketDecoder::default();
    // On the heap: as a local it sits in the task's future, which a debug build keeps large
    let mut chunk = vec![0; READ_CHUNK_BYTES].into_boxed_slice();
    let failure = loop {
        let read = match stream.read(&mut chunk).await {
            Ok(0) => break CLOSED.to_owned(),
            Ok(read) => read,
            Err(error) => break error.to_string(),
        };
        match decoder.push(chunk.get(..read).unwrap_or_default()) {
            Ok(packets) => file(&inbox, packets),
            Err(error) => break error.to_string(),
        }
        arrived.send_replace(());
    };
    locked(&inbox).failure = Some(failure);
}

async fn write_packets(mut stream: OwnedWriteHalf, mut packets: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(packet) = packets.recv().await {
        if let Err(error) = stream.write_all(&packet).await {
            tracing::debug!("an RDP packet was not sent: {error}");
            return;
        }
    }
}

impl Connection {
    /// Connects to `port` and waits for the root actor's greeting.
    pub(in crate::driver::rdp) async fn open(port: Port) -> Result<Self> {
        let connecting = TcpStream::connect(loopback(port));
        let stream = within(REPLY_TIMEOUT, "the RDP connection", connecting).await?;
        let (incoming, sending) = stream.into_split();
        let inbox = SharedInbox::default();
        let (arrived, arrivals) = watch::channel(());
        let (outgoing, packets) = mpsc::unbounded_channel();
        let connection = Self {
            reader: tokio::spawn(read_packets(incoming, Arc::clone(&inbox), arrived)),
            writer: tokio::spawn(write_packets(sending, packets)),
            inbox,
            arrivals,
            outgoing,
            turns: Mutex::default(),
        };
        connection
            .wait_for(|packet| Header::read(packet).from == Some(ROOT_ACTOR))
            .await?;
        Ok(connection)
    }

    /// The first packet already received that `matches`, without waiting for more.
    pub(in crate::driver::rdp) fn received(
        &self,
        matches: impl Fn(&Value) -> bool,
    ) -> Option<Value> {
        let mut inbox = locked(&self.inbox);
        let index = inbox.packets.iter().position(matches)?;
        inbox.packets.remove(index)
    }

    /// The first packet that `matches`, within the reply timeout.
    pub(in crate::driver::rdp) async fn wait_for(
        &self,
        matches: impl Fn(&Value) -> bool + Send,
    ) -> Result<Value> {
        self.wait_until(Instant::now() + REPLY_TIMEOUT, matches)
            .await
    }

    /// The first packet that `matches`, before `deadline`.
    pub(in crate::driver::rdp) async fn wait_until(
        &self,
        deadline: Instant,
        matches: impl Fn(&Value) -> bool + Send,
    ) -> Result<Value> {
        let mut arrivals = self.arrivals.clone();
        loop {
            // Marked seen before looking, so a packet filed meanwhile still wakes this waiter
            arrivals.mark_unchanged();
            // Asked before looking: what the reader filed before it ended is still found
            let is_closed = arrivals.has_changed().is_err();
            if let Some(packet) = self.received(&matches) {
                return Ok(packet);
            }
            if is_closed {
                let failure = locked(&self.inbox).failure.clone();
                return Err(Error::Protocol(
                    failure.unwrap_or_else(|| CLOSED.to_owned()),
                ));
            }
            let arriving = async {
                // A closed channel is seen on the next pass
                drop(arrivals.changed().await);
                Ok::<(), std::io::Error>(())
            };
            until(deadline, "an RDP packet", arriving).await?;
        }
    }

    /// [`Self::request`], its reply parsed as `T`.
    pub(in crate::driver::rdp) async fn query<T: DeserializeOwned>(
        &self,
        packet: Value,
    ) -> Result<T> {
        Ok(serde_json::from_value(self.request(packet).await?)?)
    }

    /// Sends `packet` and waits for its actor's reply; a reply naming an error is one.
    pub(in crate::driver::rdp) async fn request(&self, packet: Value) -> Result<Value> {
        self.request_within(REPLY_TIMEOUT, packet).await
    }

    /// [`Self::request`] for an actor that answers only once its work is done: the reply gets
    /// `limit`.
    pub(in crate::driver::rdp) async fn request_within(
        &self,
        limit: Duration,
        packet: Value,
    ) -> Result<Value> {
        let bytes = encode_packet(&packet)?;
        let Addressed { to: actor } = Addressed::deserialize(&packet)?;
        let turn = Arc::clone(locked(&self.turns).entry(actor.to_owned()).or_default());
        let _turn = turn.lock().await;
        self.outgoing
            .send(bytes)
            .map_err(|_unsent| Error::Protocol(CLOSED.to_owned()))?;
        let reply = self
            .wait_until(Instant::now() + limit, |incoming| {
                is_reply_from(incoming, actor)
            })
            .await?;
        if let Some(error) = reply.get("error") {
            return Err(Error::Protocol(format!("RDP error: {error} in {reply}")));
        }
        Ok(reply)
    }

    /// Resolves once the peer closes the socket. It only wakes when something arrives, so holding
    /// it open costs nothing.
    pub(in crate::driver::rdp) async fn drain_until_closed(mut self) {
        if let Err(error) = (&mut self.reader).await {
            tracing::debug!("the RDP reader stopped: {error}");
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.reader.abort();
        self.writer.abort();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::net::TcpListener;

    use crate::driver::rdp::wire::connection::*;

    /// How long a request the peer holds back is waited for.
    const UNANSWERED_LIMIT: Duration = Duration::from_millis(200);

    /// A peer that greets, then answers only once it has read `awaited` requests, newest first.
    async fn peer(awaited: usize) -> Result<Port> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = Port::new(listener.local_addr()?.port())?;
        tokio::spawn(async move {
            let (mut stream, _address) = listener.accept().await.unwrap();
            let greeting = encode_packet(&json!({ "from": ROOT_ACTOR })).unwrap();
            stream.write_all(&greeting).await.unwrap();
            let mut decoder = PacketDecoder::default();
            let mut chunk = [0; 512];
            let mut requests = Vec::new();
            loop {
                let is_complete = requests.len() >= awaited;
                if is_complete {
                    break;
                }
                let read = stream.read(&mut chunk).await.unwrap();
                requests.extend(decoder.push(&chunk[..read]).unwrap());
            }
            for request in requests.iter().rev() {
                let reply = json!({ "from": request["to"], "echo": request["to"] });
                stream
                    .write_all(&encode_packet(&reply).unwrap())
                    .await
                    .unwrap();
            }
        });
        Ok(port)
    }

    #[tokio::test]
    async fn requests_to_different_actors_overlap_and_get_their_own_replies() -> Result<()> {
        let connection = Connection::open(peer(2).await?).await?;
        let (first, second) = tokio::try_join!(
            connection.request(json!({ "to": "tab1" })),
            connection.request(json!({ "to": "tab2" })),
        )?;
        assert_eq!(first["echo"], "tab1");
        assert_eq!(second["echo"], "tab2");
        Ok(())
    }

    #[tokio::test]
    async fn requests_to_one_actor_take_turns() -> Result<()> {
        // The peer waits for both before answering, which a second request in turn never sends
        let connection = Connection::open(peer(2).await?).await?;
        let (first, second) = tokio::join!(
            connection.request_within(UNANSWERED_LIMIT, json!({ "to": "tab1" })),
            connection.request_within(UNANSWERED_LIMIT, json!({ "to": "tab1" })),
        );
        assert!(first.is_err() || second.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn a_closed_socket_ends_the_wait() -> Result<()> {
        let connection = Connection::open(peer(0).await?).await?;
        let outcome = connection.wait_for(|_packet| false).await;
        assert!(outcome.is_err_and(|error| error.to_string().contains(CLOSED)));
        Ok(())
    }
}
