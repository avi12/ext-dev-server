//! The CDP client against an in-process fake browser: `/json/list` over HTTP and one WebSocket
//! per target, on a single loopback listener.

use std::sync::{Arc, Mutex};

use dev_hot::continuity::swap::{ReplayEvent, ReplayTarget, SwapOrder, SwapSettings};
use dev_hot::driver::cdp::{CdpClient, ExtensionLoader};
use dev_hot::driver::BrowserDriver;
use dev_hot::extension::content_scripts::ContentScriptEntry;
use dev_hot::extension::refresh::{PageRefresh, Script};
use dev_hot::types::Port;
use dev_hot::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;

type CallLog = Arc<Mutex<Vec<String>>>;

/// Longer than any client waits for the socket to close.
const LINGER: std::time::Duration = std::time::Duration::from_secs(30);
/// Enough of a request to tell its method and path.
const REQUEST_LINE_PEEK: usize = 32;
/// Enough of a WebSocket handshake to name its tab.
const HANDSHAKE_PEEK: usize = 128;
/// Enough of a request to tell the target list from a socket.
const ROUTE_PEEK: usize = 16;
/// The execution contexts of the frames the fake browser reports.
const TOP_CONTEXT: u64 = 1;
const EXTENSION_CONTEXT: u64 = 2;
const CHILD_CONTEXT: u64 = 3;
const OTHER_EXTENSION_CONTEXT: u64 = 4;

struct Fake {
    client: CdpClient,
    calls: CallLog,
}

/// What the fake browser's own plumbing can fail with.
type FakeResult<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

impl Fake {
    fn calls(&self) -> Vec<String> {
        let mut calls = self
            .calls
            .lock()
            .map_or_else(|_| Vec::new(), |calls| calls.clone());
        calls.sort();
        calls
    }
}

/// The request line's path, e.g. `/devtools/page/tab-a` gives `tab-a`.
fn requested_tab(request: &str) -> FakeResult<String> {
    let path = request.split_whitespace().nth(1).ok_or("no request path")?;
    let tab = path.rsplit('/').next().ok_or("no tab in the path")?;
    Ok(tab.to_owned())
}

fn client(port: u16) -> Result<CdpClient> {
    let (loader, _requests) = ExtensionLoader::channel();
    Ok(CdpClient::new(
        Port::new(port)?,
        "Extension".to_owned(),
        loader,
    ))
}

fn target(port: u16, id: &str, kind: &str, url: &str) -> Value {
    json!({
        "id": id,
        "type": kind,
        "url": url,
        "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/{id}"),
    })
}

/// The first bytes of a request, without consuming them.
async fn peek_request(stream: &TcpStream, length: usize) -> FakeResult<String> {
    let mut peeked = vec![0_u8; length];
    let read = stream.peek(&mut peeked).await?;
    peeked.truncate(read);
    Ok(String::from_utf8_lossy(&peeked).into_owned())
}

async fn serve_http(mut stream: TcpStream, list: &str) -> FakeResult<()> {
    let request = peek_request(&stream, REQUEST_LINE_PEEK).await?;
    assert!(request.starts_with("GET /json/list"));
    let body = list.to_owned();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut sink = vec![0_u8; 4096];
    tokio::io::AsyncReadExt::read(&mut stream, &mut sink).await?;
    stream.write_all(response.as_bytes()).await?;
    // Like Chrome's DevTools server: `Connection: close` is ignored and the socket stays open.
    tokio::time::sleep(LINGER).await;
    Ok(())
}

async fn serve_websocket(stream: TcpStream, calls: CallLog) -> FakeResult<()> {
    let tab = requested_tab(&peek_request(&stream, HANDSHAKE_PEEK).await?)?;
    let mut socket = tokio_tungstenite::accept_async(stream).await?;
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let command: Value = serde_json::from_str(text.as_str())?;
        let method = command
            .get("method")
            .and_then(Value::as_str)
            .ok_or("a command without a method")?
            .to_owned();
        let context = command.pointer("/params/contextId").and_then(Value::as_u64);
        let call = context.map_or_else(
            || format!("{tab} {method}"),
            |id| format!("{tab} {method} {id}"),
        );
        let expression = command
            .pointer("/params/expression")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let is_scoped = method == "Runtime.evaluate" && expression.ends_with(".call(globalThis);");
        if let Ok(mut log) = calls.lock() {
            log.push(call);
            if is_scoped {
                log.push(format!("{tab} scoped copy"));
            }
        }
        let result = match method.as_str() {
            "Page.getFrameTree" => json!({ "frameTree": {
                "frame": { "id": "top", "url": "https://www.youtube.com/" },
                "childFrames": [{ "frame": { "id": "ad", "url": "https://example.com/" } }],
            } }),
            "Runtime.enable" => {
                for (id, frame, kind, name) in [
                    (TOP_CONTEXT, "top", "default", ""),
                    (EXTENSION_CONTEXT, "top", "isolated", "Extension"),
                    (CHILD_CONTEXT, "ad", "default", ""),
                    (OTHER_EXTENSION_CONTEXT, "top", "isolated", "Another"),
                ] {
                    let event = json!({ "method": "Runtime.executionContextCreated", "params": {
                        "context": { "id": id, "name": name, "auxData": {
                            "frameId": frame, "isDefault": kind == "default", "type": kind,
                        } },
                    } });
                    socket.send(Message::text(event.to_string())).await?;
                }
                json!({})
            }
            "Runtime.queryObjects" => json!({ "objects": { "type": "object", "objectId": "all" } }),
            "DOMDebugger.getEventListeners" => json!({ "listeners": [] }),
            // The background has a top-level `const`
            "Runtime.globalLexicalScopeNames" => json!({ "names": ["held"] }),
            "Runtime.compileScript" if expression.contains("broken(") => {
                json!({ "exceptionDetails": { "lineNumber": 0 } })
            }
            "Runtime.releaseObjectGroup" | "Runtime.compileScript" => json!({}),
            // Answers the staleness and link checks, and hands out a handle for the rest
            _ => json!({ "result": { "type": "boolean", "value": true, "objectId": "o" } }),
        };
        let reply = json!({ "id": command.get("id"), "result": result });
        socket.send(Message::text(reply.to_string())).await?;
    }
    Ok(())
}

async fn start_fake(targets: impl FnOnce(u16) -> Vec<Value>) -> Result<Fake> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let list = serde_json::to_string(&targets(port))?;
    let calls = CallLog::default();
    let served = Arc::clone(&calls);
    tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            let Ok(request) = peek_request(&stream, ROUTE_PEEK).await else {
                continue;
            };
            let is_list = request.starts_with("GET /json");
            let (list, served) = (list.clone(), Arc::clone(&served));
            tokio::spawn(async move {
                if is_list {
                    return serve_http(stream, &list).await;
                }
                serve_websocket(stream, served).await
            });
        }
    });
    Ok(Fake {
        client: client(port)?,
        calls,
    })
}

fn mixed_targets(port: u16) -> Vec<Value> {
    vec![
        target(port, "tab-a", "page", "https://www.youtube.com/watch?v=1"),
        target(port, "tab-b", "page", "https://www.youtube.com/"),
        target(port, "other", "page", "https://example.com/"),
        target(
            port,
            "worker",
            "service_worker",
            "https://www.youtube.com/sw.js",
        ),
        json!({ "id": "held", "type": "page", "url": "https://www.youtube.com/held" }),
    ]
}

/// The manifest's two entries on the video site: `main.js` in the page's world, `bridge.js` isolated.
fn youtube_entries() -> Vec<ContentScriptEntry> {
    serde_json::from_value(json!([
        { "matches": ["https://www.youtube.com/*"], "js": ["main.js"], "world": "MAIN" },
        { "matches": ["https://www.youtube.com/*"], "js": ["bridge.js"] },
    ]))
    .unwrap_or_default()
}

#[tokio::test]
async fn matching_pages_are_evaluated_into_their_own_matching_frames() -> Result<()> {
    let fake = start_fake(mixed_targets).await?;
    let refresh = PageRefresh {
        matches: vec!["https://www.youtube.com/*".to_owned()],
        page_scripts: vec![Script {
            file: "main.js".to_owned(),
            source: "run()".into(),
            copy: "main.js?ext-dev-build=1".to_owned(),
        }],
        isolated_scripts: vec![Script {
            file: "bridge.js".to_owned(),
            source: "bridge()".into(),
            copy: "bridge.js?ext-dev-build=1".to_owned(),
        }],
        entries: youtube_entries(),
        ..PageRefresh::default()
    };
    assert_eq!(fake.client.refresh_pages(&refresh).await?, 2);
    // Context 1: the staleness check, the styles, the page script and the mark. Context 2: the
    // link check, the ledger check (the fake keeps one), the old copy released from it, the new
    // copy named, then the isolated script - no scan of the heap
    let per_tab = |tab: &str| {
        let mut calls = vec!["Page.getFrameTree", "Runtime.enable"];
        calls.extend(["Runtime.evaluate 1"; 4]);
        calls.extend(["Runtime.evaluate 2"; 5]);
        calls
            .into_iter()
            .map(|call| format!("{tab} {call}"))
            .collect::<Vec<_>>()
    };
    let mut expected = [per_tab("tab-a"), per_tab("tab-b")].concat();
    expected.sort();
    assert_eq!(fake.calls(), expected);
    Ok(())
}

fn scripts_refresh(swap: SwapSettings) -> PageRefresh {
    let script = |file: &str| Script {
        file: file.to_owned(),
        source: format!("{file}()").into(),
        copy: format!("{file}?ext-dev-build=1"),
    };
    PageRefresh {
        matches: vec!["https://www.youtube.com/*".to_owned()],
        page_scripts: vec![script("main.js")],
        isolated_scripts: vec![script("bridge.js")],
        entries: youtube_entries(),
        swap: Arc::new(swap),
        ..PageRefresh::default()
    }
}

fn calls_of(tab: &str, calls: &[&str]) -> Vec<String> {
    calls.iter().map(|call| format!("{tab} {call}")).collect()
}

#[tokio::test]
async fn new_first_runs_the_new_copies_then_releases_the_old_ones() -> Result<()> {
    let fake =
        start_fake(|port| vec![target(port, "tab", "page", "https://www.youtube.com/")]).await?;
    let swap = SwapSettings {
        is_main_world_tracked: true,
        order: SwapOrder::NewFirst,
        cleanup_selectors: vec!["[data-leftover]".to_owned()],
        replay_events: vec![ReplayEvent {
            script: "main.js".to_owned(),
            target: ReplayTarget::Document,
            kind: "ready".to_owned(),
        }],
        ..SwapSettings::default()
    };
    assert_eq!(fake.client.refresh_pages(&scripts_refresh(swap)).await?, 1);
    // Context 1: staleness, ledger, styles, cleanup, the new copy, the old one released, the
    // replay and the mark. Context 2: link and ledger checks, the copy named and run, the old one
    // released
    let mut expected = calls_of("tab", &["Page.getFrameTree", "Runtime.enable"]);
    expected.extend(calls_of("tab", &["Runtime.evaluate 1"; 8]));
    expected.extend(calls_of("tab", &["Runtime.evaluate 2"; 5]));
    expected.sort();
    assert_eq!(fake.calls(), expected);
    Ok(())
}

#[tokio::test]
async fn a_tab_running_a_script_that_never_swaps_is_reloaded() -> Result<()> {
    let fake =
        start_fake(|port| vec![target(port, "tab", "page", "https://www.youtube.com/")]).await?;
    let swap = SwapSettings {
        reload_tabs_for: vec!["main.js".to_owned()],
        ..SwapSettings::default()
    };
    let mut refresh = scripts_refresh(swap);
    refresh.reload_files.insert("main.js".to_owned());
    assert_eq!(fake.client.refresh_pages(&refresh).await?, 1);
    assert_eq!(fake.calls(), calls_of("tab", &["Page.reload"]));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_browser_that_never_answers_times_out() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _peer)) = listener.accept().await {
            held.push(stream);
        }
    });
    let silent = client(port)?;
    assert!(matches!(
        silent.list_targets().await,
        Err(dev_hot::Error::Timeout(_))
    ));
    Ok(())
}

#[tokio::test]
async fn a_registered_script_is_handed_only_to_the_frames_it_matches() -> Result<()> {
    let fake =
        start_fake(|port| vec![target(port, "tab", "page", "https://www.youtube.com/")]).await?;
    let mut refresh = scripts_refresh(SwapSettings::default());
    let registered: Vec<ContentScriptEntry> = serde_json::from_value(json!([{
        "id": "twitch",
        "matches": ["https://www.twitch.tv/*"],
        "js": ["twitch.js"],
        "runAt": "document_idle",
    }]))?;
    refresh.entries.extend(registered);
    refresh.isolated_scripts.push(Script {
        file: "twitch.js".to_owned(),
        source: "twitch()".into(),
        copy: "twitch.js?ext-dev-build=1".to_owned(),
    });
    assert_eq!(fake.client.refresh_pages(&refresh).await?, 1);
    // As without it: the YouTube tab's isolated world runs bridge.js alone
    let mut expected = calls_of("tab", &["Page.getFrameTree", "Runtime.enable"]);
    expected.extend(calls_of("tab", &["Runtime.evaluate 1"; 4]));
    expected.extend(calls_of("tab", &["Runtime.evaluate 2"; 5]));
    expected.sort();
    assert_eq!(fake.calls(), expected);
    Ok(())
}

#[tokio::test]
async fn a_background_with_declarations_is_swapped_in_its_own_scope() -> Result<()> {
    let fake = start_fake(|port| {
        let url = "chrome-extension://abc/sw.js";
        vec![target(port, "worker", "service_worker", url)]
    })
    .await?;
    let script = |source: &str| Script {
        file: "sw.js".to_owned(),
        source: source.into(),
        copy: String::new(),
    };
    let build = |source: &str| PageRefresh {
        background: Some(script(source)),
        ..PageRefresh::default()
    };
    assert!(fake
        .client
        .swap_background(&build("broken("))
        .await
        .is_err());
    // Nothing of the old copy was released
    assert!(!fake
        .calls()
        .iter()
        .any(|call| call.contains("queryObjects")));
    let edited = build("const held = 2;");
    assert!(fake.client.swap_background(&edited).await?);
    assert!(fake.calls().contains(&"worker scoped copy".to_owned()));
    Ok(())
}
