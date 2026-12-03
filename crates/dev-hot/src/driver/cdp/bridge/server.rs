//! The debug port the bridge serves: `/json/version`, `/json/list`, `/json/close/<id>` and a
//! WebSocket per target and for the browser, all under one secret path.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::sleep;
use tokio_tungstenite::accept_async_with_config;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use crate::driver::cdp::bridge::upstream::{Upstream, MAX_MESSAGE_BYTES};
use crate::driver::cdp::Endpoint;
use crate::driver::net::{within, LOOPBACK};
use crate::error::{Error, Result};

const HEAD_TIMEOUT: Duration = Duration::from_secs(3);
const HEAD_RETRY_DELAY: Duration = Duration::from_millis(5);
const MAX_HEAD_BYTES: usize = 8 * 1024;
const HEAD_END: &str = "\r\n\r\n";
const UPGRADE_HEADER: &str = "upgrade: websocket";
/// A web page's requests carry it; the dev server's never do.
const ORIGIN_HEADER: &str = "\r\norigin:";
const VERSION_PATH: &str = "/json/version";
const LIST_PATH: &str = "/json/list";
const CLOSE_PATH: &str = "/json/close/";
const BROWSER_PATH: &str = "/devtools/browser";
const PAGE_PATH: &str = "/devtools/page/";

/// A path no other program can guess: each `RandomState` is seeded from the system's randomness.
pub(super) fn secret_path() -> String {
    let word = || RandomState::new().build_hasher().finish();
    format!("/{:016x}{:016x}", word(), word())
}

fn socket_url(endpoint: &Endpoint, path: &str) -> String {
    format!(
        "ws://{LOOPBACK}:{}{}{path}",
        endpoint.port.get(),
        endpoint.base
    )
}

/// The request head, left unread so a WebSocket handshake can still read it.
async fn peek_head(stream: &TcpStream) -> Result<String> {
    let mut buffer = vec![0; MAX_HEAD_BYTES];
    loop {
        let length = stream.peek(&mut buffer).await?;
        let received = String::from_utf8_lossy(buffer.get(..length).unwrap_or_default());
        if let Some((head, _body)) = received.split_once(HEAD_END) {
            return Ok(head.to_owned());
        }
        let is_over = length == 0 || length == MAX_HEAD_BYTES;
        if is_over {
            return Err(Error::Protocol("an unreadable request".to_owned()));
        }
        sleep(HEAD_RETRY_DELAY).await;
    }
}

/// The path after the secret one, for a request this server answers.
fn asked_path<'head>(head: &'head str, base: &str) -> Option<&'head str> {
    let is_from_a_web_page = head.to_ascii_lowercase().contains(ORIGIN_HEADER);
    let target = head.split_whitespace().nth(1)?;
    target.strip_prefix(base).filter(|_| !is_from_a_web_page)
}

async fn list(upstream: &Upstream, endpoint: &Endpoint) -> Result<Value> {
    let reply = upstream.call(None, "Target.getTargets", json!({})).await?;
    let targets = reply.get("targetInfos").and_then(Value::as_array);
    let listed = targets.into_iter().flatten().filter_map(|target| {
        let id = target.get("targetId")?.as_str()?;
        Some(json!({
            "id": id,
            "type": target.get("type")?,
            "url": target.get("url")?,
            "title": target.get("title").cloned().unwrap_or_default(),
            "webSocketDebuggerUrl": socket_url(endpoint, &format!("{PAGE_PATH}{id}")),
        }))
    });
    Ok(Value::Array(listed.collect()))
}

async fn answer(upstream: &Upstream, endpoint: &Endpoint, path: &str) -> Result<Value> {
    let is_version = path == VERSION_PATH;
    if is_version {
        return Ok(json!({ "webSocketDebuggerUrl": socket_url(endpoint, BROWSER_PATH) }));
    }
    let is_list = path == LIST_PATH;
    if is_list {
        return list(upstream, endpoint).await;
    }
    let Some(id) = path.strip_prefix(CLOSE_PATH) else {
        return Err(Error::Protocol(format!("no such path: {path}")));
    };
    let parameters = json!({ "targetId": id });
    upstream.call(None, "Target.closeTarget", parameters).await
}

/// Relays one WebSocket client through a session of its own until either side closes.
async fn relay(upstream: &Upstream, stream: TcpStream, path: &str) -> Result<()> {
    let root = match path.strip_prefix(PAGE_PATH) {
        Some(id) => {
            let parameters = json!({ "targetId": id, "flatten": true });
            upstream.attach("Target.attachToTarget", parameters).await?
        }
        None => {
            upstream
                .attach("Target.attachToBrowserTarget", json!({}))
                .await?
        }
    };
    let (outbox, mut inbox) = mpsc::unbounded_channel();
    let client = upstream.connect(&root, outbox);
    let outcome = async {
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let socket = accept_async_with_config(stream, Some(config)).await?;
        let (mut sink, mut messages) = socket.split();
        loop {
            tokio::select! {
                () = upstream.closed() => break,
                Some(text) = inbox.recv() => sink.send(Message::text(text)).await?,
                message = messages.next() => match message {
                    Some(Ok(Message::Text(text))) => upstream.forward(&client, text.as_str())?,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                },
            }
        }
        Ok::<_, Error>(())
    }
    .await;
    upstream.disconnect(client).await;
    outcome
}

async fn handle(upstream: &Upstream, endpoint: &Endpoint, mut stream: TcpStream) -> Result<()> {
    let head = within(HEAD_TIMEOUT, "a request to the bridge", peek_head(&stream)).await?;
    let Some(path) = asked_path(&head, &endpoint.base) else {
        return Ok(());
    };
    if head.to_ascii_lowercase().contains(UPGRADE_HEADER) {
        return relay(upstream, stream, path).await;
    }
    let mut request = vec![0; head.len() + HEAD_END.len()];
    stream.read_exact(&mut request).await?;
    let body = answer(upstream, endpoint, path).await?.to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close{HEAD_END}{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    Ok(())
}

pub(super) async fn serve(
    listener: TcpListener,
    upstream: Arc<Upstream>,
    endpoint: Endpoint,
    stopped: CancellationToken,
) {
    loop {
        let accepted = tokio::select! {
            () = stopped.cancelled() => return,
            () = upstream.closed() => return,
            accepted = listener.accept() => accepted,
        };
        let Ok((stream, _peer)) = accepted else {
            continue;
        };
        let upstream = Arc::clone(&upstream);
        let endpoint = endpoint.clone();
        tokio::spawn(async move {
            if let Err(error) = handle(&upstream, &endpoint, stream).await {
                tracing::debug!("a bridged request failed: {error}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::bridge::server::*;

    #[test]
    fn only_the_secret_path_without_an_origin_is_answered() {
        let asked = "GET /s3cret/json/list HTTP/1.1\r\nHost: 127.0.0.1";
        assert_eq!(asked_path(asked, "/s3cret"), Some("/json/list"));
        assert_eq!(asked_path("GET /json/list HTTP/1.1", "/s3cret"), None);
        let from_a_page = format!("{asked}\r\nOrigin: https://example.com");
        assert_eq!(asked_path(&from_a_page, "/s3cret"), None);
        assert_ne!(secret_path(), secret_path());
    }
}
