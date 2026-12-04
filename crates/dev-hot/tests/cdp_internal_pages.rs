//! What the supervisor leaves to run in every new document, against an in-process fake browser: the
//! script is then run by Bun in a bare world per protocol. A page's session outlives its
//! navigations, so only the script itself can tell the browser's own pages apart.

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use dev_hot::continuity::swap::SwapSettings;
use dev_hot::driver::cdp::{CdpClient, ExtensionLoader};
use dev_hot::extension::refresh::PageRefresh;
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
/// Runs the script from stdin in a world of each protocol and prints those whose listeners it
/// took over.
const PROBE: &str = r#"
const { createContext, runInContext } = require("node:vm");
const source = require("node:fs").readFileSync(0, "utf8");
const taken = ["chrome:", "edge:", "chrome-untrusted:", "devtools:", "opera:", "chrome-extension:",
  "http:", "https:", "file:", "about:"].filter(protocol => {
  class EventTarget {
    addEventListener() {}
    removeEventListener() {}
  }
  const original = EventTarget.prototype.addEventListener;
  runInContext(source, createContext({ location: { protocol }, EventTarget }));
  return EventTarget.prototype.addEventListener !== original;
});
process.stdout.write(taken.join(" "));
"#;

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

/// Answers every command, reporting each one; the auto-attach brings a new tab, still blank.
async fn serve_browser(
    stream: TcpStream,
    commands: mpsc::UnboundedSender<Value>,
) -> FakeResult<()> {
    let mut socket = tokio_tungstenite::accept_async(stream).await?;
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let command: Value = serde_json::from_str(text.as_str())?;
        let reply = json!({ "id": command.get("id"), "result": {} });
        let is_browser_wide_attach = command.get("method") == Some(&json!("Target.setAutoAttach"))
            && command.get("sessionId").is_none();
        commands.send(command)?;
        socket.send(Message::text(reply.to_string())).await?;
        if is_browser_wide_attach {
            let attached = json!({
                "method": "Target.attachedToTarget",
                "params": {
                    "sessionId": "tab",
                    "targetInfo": { "targetId": "1", "type": "page", "url": "" },
                    "waitingForDebugger": true,
                },
            });
            socket.send(Message::text(attached.to_string())).await?;
        }
    }
    Ok(())
}

/// The protocols of the documents in which `source` takes the page's listeners over.
fn taken_over(source: &str) -> FakeResult<String> {
    let mut bun = Command::new("bun")
        .args(["-e", PROBE])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = bun.stdin.take().ok_or("bun takes no input")?;
    std::io::Write::write_all(&mut stdin, source.as_bytes())?;
    drop(stdin);
    let output = bun.wait_with_output()?;
    assert!(output.status.success(), "the probe failed");
    Ok(String::from_utf8(output.stdout)?)
}

#[tokio::test]
async fn the_page_ledger_leaves_the_browsers_own_pages_alone() -> FakeResult<()> {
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
    let client = CdpClient::new(Port::new(port)?, "Extension".to_owned(), loader);
    let hold = client.holding_loads().await?;
    let refresh = PageRefresh {
        swap: Arc::new(SwapSettings {
            is_main_world_tracked: true,
            ..SwapSettings::default()
        }),
        ..PageRefresh::default()
    };
    let _supervised = client.supervising_loads(hold, "abc", refresh);

    let source = timeout(PATIENCE, async {
        while let Some(command) = commands.recv().await {
            let is_left_for_new_documents =
                command.get("method") == Some(&json!("Page.addScriptToEvaluateOnNewDocument"));
            if is_left_for_new_documents {
                let source = command.pointer("/params/source").and_then(Value::as_str);
                return source.map(str::to_owned);
            }
        }
        None
    })
    .await?
    .ok_or("no script was left for new documents")?;

    assert_eq!(taken_over(&source)?, "http: https: file: about:");
    Ok(())
}

#[tokio::test]
async fn a_pages_web_workers_are_attached_so_they_can_be_resumed() -> FakeResult<()> {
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
    let client = CdpClient::new(Port::new(port)?, "Extension".to_owned(), loader);
    let hold = client.holding_loads().await?;
    let _supervised = client.supervising_loads(hold, "abc", PageRefresh::default());

    let filter = timeout(PATIENCE, async {
        while let Some(command) = commands.recv().await {
            let is_the_pages_attach = command.get("method") == Some(&json!("Target.setAutoAttach"))
                && command.get("sessionId") == Some(&json!("tab"));
            if is_the_pages_attach {
                return command.pointer("/params/filter").cloned();
            }
        }
        None
    })
    .await?
    .ok_or("the page attached to nothing")?;

    let kinds = filter.as_array().ok_or("the filter is no list")?;
    assert!(kinds.contains(&json!({ "type": "worker" })));
    Ok(())
}
