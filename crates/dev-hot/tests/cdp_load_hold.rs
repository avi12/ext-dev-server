//! What the CDP client asks of a browser before the extension is loaded into it, against an
//! in-process fake browser: `/json/version` over HTTP and the browser's own WebSocket.

use std::time::Duration;

use dev_hot::continuity::resume::{RestartSettings, ResumeSettings};
use dev_hot::driver::cdp::{CdpClient, ExtensionLoader};
use dev_hot::types::Port;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

/// Longer than the fake browser needs for anything it is asked.
const PATIENCE: Duration = Duration::from_secs(5);
const REQUEST_BYTES: usize = 4096;

type FakeResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

async fn serve_version(mut stream: TcpStream, port: u16) -> FakeResult<()> {
    let mut request = vec![0_u8; REQUEST_BYTES];
    let read = stream.read(&mut request).await?;
    assert!(request.starts_with(b"GET /json/version") && read > 0);
    let url = format!("ws://127.0.0.1:{port}/devtools/browser/fake");
    let body = json!({ "webSocketDebuggerUrl": url }).to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    Ok(())
}

/// Answers every command, reporting each one, then `None` once the socket closes.
async fn serve_browser(
    stream: TcpStream,
    commands: mpsc::UnboundedSender<Option<Value>>,
) -> FakeResult<()> {
    let mut socket = tokio_tungstenite::accept_async(stream).await?;
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let command: Value = serde_json::from_str(text.as_str())?;
        let reply = json!({ "id": command.get("id"), "result": {} });
        commands.send(Some(command))?;
        socket.send(Message::text(reply.to_string())).await?;
    }
    commands.send(None)?;
    Ok(())
}

#[tokio::test]
async fn targets_and_downloads_are_held_before_a_load_and_let_go_without_one() -> FakeResult<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let (sender, mut commands) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (version, _peer) = listener.accept().await?;
        serve_version(version, port).await?;
        let (browser, _peer) = listener.accept().await?;
        serve_browser(browser, sender).await
    });
    let (loader, _requests) = ExtensionLoader::channel();
    let client =
        CdpClient::new(Port::new(port)?, "Extension".to_owned(), loader).resuming(ResumeSettings {
            urls: vec!["https://example.com/media*".to_owned()],
            identity: Vec::new(),
            sabr: vec!["https://example.com/stream*".to_owned()],
            restart: RestartSettings::OFF,
        });

    let hold = client.holding_loads().await?;

    let mut asked = Vec::new();
    while let Ok(Some(command)) = commands.try_recv() {
        asked.push(command);
    }
    let methods: Vec<&str> = asked
        .iter()
        .filter_map(|command| command.get("method")?.as_str())
        .collect();
    assert_eq!(methods, ["Target.setAutoAttach", "Fetch.enable"]);
    let patterns = asked.last().and_then(|enable| {
        let patterns = enable.pointer("/params/patterns")?.as_array()?;
        Some(patterns.len())
    });
    // The ranged downloads, and the SABR requests with their responses
    assert_eq!(patterns, Some(3));

    drop(hold);
    let closed = timeout(PATIENCE, commands.recv()).await?;
    assert_eq!(closed, Some(None));
    Ok(())
}
