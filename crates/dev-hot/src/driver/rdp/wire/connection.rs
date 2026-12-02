//! One RDP connection: framing, request/reply correlation by actor, and a bounded queue of packets
//! nobody asked for yet.

use std::collections::VecDeque;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;

use crate::driver::net::{loopback, until, within};
use crate::driver::rdp::wire::packet::{encode_packet, PacketDecoder};
use crate::driver::rdp::ROOT_ACTOR;
use crate::error::{Error, Result};
use crate::types::Port;

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const READ_CHUNK_BYTES: usize = 8192;
const MAX_QUEUED_PACKETS: usize = 512;

/// One RDP connection: framing, a bounded queue of packets nobody asked for yet, and deadlines.
#[derive(Debug)]
pub(in crate::driver::rdp) struct Connection {
    stream: TcpStream,
    decoder: PacketDecoder,
    queue: VecDeque<Value>,
    /// What each read fills. On the heap: as a local it sits in the future of every call waiting
    /// on the socket, which overflows a debug build's main thread on Windows.
    chunk: Box<[u8]>,
}

/// A reply comes from the actor the request went to and, unlike an event, carries no type.
fn is_reply_from(packet: &Value, actor: &Value) -> bool {
    packet.get("from") == Some(actor) && packet.get("type").is_none()
}

impl Connection {
    /// Connects to `port` and waits for the root actor's greeting.
    pub(in crate::driver::rdp) async fn open(port: Port) -> Result<Self> {
        let connecting = TcpStream::connect(loopback(port));
        let mut connection = Self {
            stream: within(REPLY_TIMEOUT, "the RDP connection", connecting).await?,
            decoder: PacketDecoder::default(),
            queue: VecDeque::new(),
            chunk: vec![0; READ_CHUNK_BYTES].into_boxed_slice(),
        };
        connection
            .wait_for(|packet| packet.get("from").and_then(Value::as_str) == Some(ROOT_ACTOR))
            .await?;
        Ok(connection)
    }

    async fn fill(&mut self, deadline: Instant) -> Result<()> {
        let reading = self.stream.read(&mut self.chunk);
        let read = until(deadline, "an RDP packet", reading).await?;
        let bytes = self.chunk.get(..read).unwrap_or_default();
        if bytes.is_empty() {
            return Err(Error::Protocol("the RDP socket closed".to_owned()));
        }
        for packet in self.decoder.push(bytes)? {
            let is_queue_full = self.queue.len() >= MAX_QUEUED_PACKETS;
            if is_queue_full {
                self.queue.pop_front();
            }
            self.queue.push_back(packet);
        }
        Ok(())
    }

    /// The first packet already received that `matches`, without waiting for more.
    pub(in crate::driver::rdp) fn received(
        &mut self,
        matches: impl Fn(&Value) -> bool,
    ) -> Option<Value> {
        let index = self.queue.iter().position(matches)?;
        self.queue.remove(index)
    }

    /// The first packet that `matches`, within the reply timeout.
    pub(in crate::driver::rdp) async fn wait_for(
        &mut self,
        matches: impl Fn(&Value) -> bool + Send,
    ) -> Result<Value> {
        self.wait_until(Instant::now() + REPLY_TIMEOUT, matches)
            .await
    }

    /// The first packet that `matches`, before `deadline`.
    pub(in crate::driver::rdp) async fn wait_until(
        &mut self,
        deadline: Instant,
        matches: impl Fn(&Value) -> bool + Send,
    ) -> Result<Value> {
        loop {
            let found = self.queue.iter().position(&matches);
            if let Some(packet) = found.and_then(|index| self.queue.remove(index)) {
                return Ok(packet);
            }
            self.fill(deadline).await?;
        }
    }

    /// Sends `packet` and waits for its actor's reply; a reply naming an error is one.
    pub(in crate::driver::rdp) async fn request(&mut self, packet: Value) -> Result<Value> {
        self.request_within(REPLY_TIMEOUT, packet).await
    }

    /// [`Self::request`] for an actor that answers only once its work is done: the reply gets
    /// `limit`.
    pub(in crate::driver::rdp) async fn request_within(
        &mut self,
        limit: Duration,
        packet: Value,
    ) -> Result<Value> {
        let bytes = encode_packet(&packet)?;
        within(
            REPLY_TIMEOUT,
            "sending an RDP packet",
            self.stream.write_all(&bytes),
        )
        .await?;
        let actor = packet.get("to").unwrap_or(&Value::Null);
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

    /// Reads and drops whatever arrives until the peer closes the socket. It only wakes when
    /// something arrives, so holding it open costs nothing.
    pub(in crate::driver::rdp) async fn drain_until_closed(mut self) {
        while matches!(self.stream.read(&mut self.chunk).await, Ok(read) if read > 0) {}
    }
}
