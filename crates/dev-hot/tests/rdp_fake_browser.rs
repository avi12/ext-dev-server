//! The RDP client against an in-process fake Firefox.

use std::sync::{Arc, Mutex};

use dev_hot::driver::rdp::{encode_packet, PacketDecoder, PrefValue, RdpClient};
use dev_hot::driver::BrowserDriver;
use dev_hot::refresh::{PageRefresh, Script};
use dev_hot::types::Port;
use dev_hot::Result;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

type CallLog = Arc<Mutex<Vec<String>>>;

fn field<'request>(request: &'request Value, name: &str) -> &'request str {
    request
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn replies(request: &Value) -> Vec<Value> {
    let from = field(request, "to");
    match field(request, "type") {
        "getRoot" => vec![json!({
            "from": from,
            "addonsActor": "addons",
            "preferenceActor": "prefs",
        })],
        "getCharPref" => vec![json!({ "from": from, "value": "1.0" })],
        "getBoolPref" => vec![json!({ "from": from, "error": "unknownPref" })],
        "setCharPref" | "setBoolPref" | "clearUserPref" => vec![json!({ "from": from })],
        "installTemporaryAddon" => vec![json!({ "from": from, "addon": { "id": "a@b.c" } })],
        "listTabs" => vec![json!({ "from": from, "tabs": [
            { "actor": "tab1", "url": "https://www.youtube.com/watch" },
            { "actor": "tab2", "url": "https://example.com/" },
        ] })],
        "getTarget" => vec![json!({ "from": from, "frame": { "consoleActor": "console" } })],
        _ => vec![
            json!({ "from": from, "resultID": "r" }),
            json!({ "from": from, "type": "evaluationResult", "resultID": "r", "result": true }),
        ],
    }
}

async fn serve(mut stream: TcpStream, calls: CallLog) -> Result<()> {
    stream
        .write_all(&encode_packet(&json!({ "from": "root" }))?)
        .await?;
    let mut decoder = PacketDecoder::default();
    let mut chunk = vec![0_u8; 4096];
    loop {
        let read = stream.read(&mut chunk).await.unwrap_or(0);
        if read == 0 {
            return Ok(());
        }
        let received = chunk.get(..read).unwrap_or_default();
        for request in decoder.push(received)? {
            let call = format!("{} {}", field(&request, "to"), field(&request, "type"));
            if let Ok(mut log) = calls.lock() {
                log.push(call);
            }
            for reply in replies(&request) {
                stream.write_all(&encode_packet(&reply)?).await?;
            }
        }
    }
}

fn logged(calls: &CallLog) -> Vec<String> {
    calls.lock().map_or_else(|_| Vec::new(), |log| log.clone())
}

async fn start_fake() -> Result<(RdpClient, CallLog)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = Port::new(listener.local_addr()?.port())?;
    let calls = CallLog::default();
    let served = Arc::clone(&calls);
    tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            tokio::spawn(serve(stream, Arc::clone(&served)));
        }
    });
    Ok((RdpClient::new(port, "build".into()), calls))
}

#[tokio::test]
async fn the_extension_is_installed_as_a_temporary_add_on() -> Result<()> {
    let (client, calls) = start_fake().await?;
    client.reload_extension(&PageRefresh::default()).await?;
    assert_eq!(
        logged(&calls),
        ["root getRoot", "addons installTemporaryAddon"]
    );
    Ok(())
}

#[tokio::test]
async fn only_matching_tabs_are_evaluated_into() -> Result<()> {
    let (client, calls) = start_fake().await?;
    let refresh = PageRefresh {
        matches: vec!["https://www.youtube.com/*".to_owned()],
        page_scripts: ["one", "two"]
            .map(|source| Script {
                file: format!("{source}.js"),
                source: source.to_owned(),
                copy: format!("{source}.js"),
            })
            .into(),
        entries: serde_json::from_value(json!([{
            "matches": ["https://www.youtube.com/*"],
            "js": ["one.js", "two.js"],
            "world": "MAIN",
        }]))?,
        ..PageRefresh::default()
    };
    assert_eq!(client.refresh_pages(&refresh).await?, 1);
    // The staleness check, the styles, both scripts and the mark
    let evaluations = ["console evaluateJSAsync"; 5];
    assert_eq!(
        logged(&calls),
        [&["root listTabs", "tab1 getTarget"][..], &evaluations].concat()
    );
    Ok(())
}

#[tokio::test]
async fn a_session_pref_is_set_and_put_back() -> Result<()> {
    let (client, calls) = start_fake().await?;
    let muted = PrefValue::Char("0.0".to_owned());
    let previous = client.replace_pref("media.volume_scale", &muted).await?;
    assert_eq!(previous, Some(PrefValue::Char("1.0".to_owned())));
    client
        .restore_pref("media.volume_scale", previous.as_ref())
        .await?;
    let unset = client.replace_pref("a.b", &PrefValue::Bool(true)).await?;
    assert_eq!(unset, None);
    client.restore_pref("a.b", unset.as_ref()).await?;
    assert_eq!(
        logged(&calls),
        [
            "root getRoot",
            "prefs getCharPref",
            "prefs setCharPref",
            "root getRoot",
            "prefs setCharPref",
            "root getRoot",
            "prefs getBoolPref",
            "prefs setBoolPref",
            "root getRoot",
            "prefs clearUserPref",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn waiting_for_the_close_ends_when_the_debugger_goes_away() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = Port::new(listener.local_addr()?.port())?;
    let hello = encode_packet(&json!({ "from": "root" }))?;
    tokio::spawn(async move {
        // The stream drops after the greeting, as when the browser closes
        if let Ok((mut stream, _peer)) = listener.accept().await {
            stream.write_all(&hello).await.ok();
        }
    });
    RdpClient::new(port, "build".into()).wait_closed().await
}
