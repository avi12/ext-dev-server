//! The RDP client against an in-process fake Firefox.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dev_hot::continuity::swap::SwapSettings;
use dev_hot::driver::rdp::{encode_packet, PacketDecoder, PrefValue, RdpClient};
use dev_hot::driver::BrowserDriver;
use dev_hot::extension::refresh::{PageRefresh, Script};
use dev_hot::types::Port;
use dev_hot::Result;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

type CallLog = Arc<Mutex<Vec<String>>>;

/// Seeded into the call log of a fake whose add-on has a page open in a tab.
const HAS_OWN_TABS: &str = "has own tabs";
const OWN_TABS: &str = r#"[{"url":"moz-extension://uuid/popup.html","isSelected":false,"place":{"windowIndex":0,"tabIndex":0,"isPinned":false}}]"#;
/// Logged for the evaluation that is handed the listed tabs back.
const REOPENED: &str = "reopened the listed tabs";

fn field<'request>(request: &'request Value, name: &str) -> &'request str {
    request
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Seeded into the call log of a fake that answers an install as a just started Firefox does.
const SLOW_INSTALL: &str = "slow install";
/// Longer than any other reply is waited for.
const SLOW_INSTALL_DELAY: Duration = Duration::from_secs(6);

/// One evaluation in the parent process's console.
const PARENT_EVALUATION: [&str; 3] = [
    "root getProcess",
    "process getTarget",
    "parent evaluateJSAsync",
];
/// What is asked before the install of an add-on with no tabs of its own and no content scripts:
/// the content scripts' hook and the runtime state; its open pages; then its sidebars, tabs, added
/// host permissions and menus.
const BEFORE_PAGES: usize = 2;
const AFTER_PAGES: usize = 4;

fn replies(request: &Value, calls: &[String]) -> Vec<Value> {
    let from = field(request, "to");
    match field(request, "type") {
        // The first navigation finds its tab replaced, as right after a launch
        "navigateTo" => {
            let navigations = calls.iter().filter(|call| call.ends_with("navigateTo"));
            let is_first = navigations.count() == 1;
            if is_first {
                return vec![json!({ "from": from, "error": "Error" })];
            }
            vec![json!({ "from": from })]
        }
        "getRoot" => vec![json!({
            "from": from,
            "addonsActor": "addons",
            "preferenceActor": "prefs",
        })],
        "getCharPref" => vec![json!({ "from": from, "value": "1.0" })],
        "getBoolPref" => vec![json!({ "from": from, "error": "unknownPref" })],
        "setCharPref" | "setBoolPref" | "clearUserPref" => vec![json!({ "from": from })],
        "installTemporaryAddon" => vec![json!({ "from": from, "addon": { "id": "a@b.c" } })],
        // The add-on's own tabs
        "evaluateJSAsync" if field(request, "text").contains("navigator:geckoview") => {
            let has_tabs = calls.iter().any(|call| call == HAS_OWN_TABS);
            let listed = if has_tabs { OWN_TABS } else { "[]" };
            vec![
                json!({ "from": from, "resultID": "r" }),
                json!({ "from": from, "type": "evaluationResult", "resultID": "r", "result": listed }),
            ]
        }
        "listAddons" => vec![json!({ "from": from, "addons": [] })],
        "listTabs" => vec![json!({ "from": from, "tabs": [
            { "actor": "tab1", "url": "https://www.youtube.com/watch" },
            { "actor": "tab2", "url": "https://example.com/" },
        ] })],
        "getProcess" => vec![json!({ "from": from, "processDescriptor": { "actor": "process" } })],
        "getTarget" => vec![json!({
            "from": from,
            "frame": { "consoleActor": "console" },
            "process": { "consoleActor": "parent" },
        })],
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
        let is_closed = read == 0;
        if is_closed {
            return Ok(());
        }
        let received = chunk.get(..read).unwrap_or_default();
        for request in decoder.push(received)? {
            let call = format!("{} {}", field(&request, "to"), field(&request, "type"));
            let is_reopening = field(&request, "text").contains(OWN_TABS);
            if let Ok(mut log) = calls.lock() {
                log.push(call);
                log.extend(is_reopening.then(|| REOPENED.to_owned()));
            }
            let is_slow_install = field(&request, "type") == "installTemporaryAddon"
                && logged(&calls).iter().any(|entry| entry == SLOW_INSTALL);
            if is_slow_install {
                sleep(SLOW_INSTALL_DELAY).await;
            }
            for reply in replies(&request, &logged(&calls)) {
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
    let install = ["root getRoot", "addons installTemporaryAddon"];
    let expected = [
        &PARENT_EVALUATION.repeat(BEFORE_PAGES)[..],
        &["root listAddons"],
        &PARENT_EVALUATION.repeat(AFTER_PAGES),
        &install,
        &PARENT_EVALUATION,
        &["root listAddons"],
    ]
    .concat();
    assert_eq!(logged(&calls), expected);
    Ok(())
}

#[tokio::test]
async fn an_install_answered_once_firefox_has_started_up_is_waited_for() -> Result<()> {
    let (client, calls) = start_fake().await?;
    if let Ok(mut log) = calls.lock() {
        log.push(SLOW_INSTALL.to_owned());
    }
    assert_eq!(client.install_temporary_addon("build").await?, "a@b.c");
    let installs = logged(&calls)
        .iter()
        .filter(|call| call.ends_with("installTemporaryAddon"))
        .count();
    assert_eq!(installs, 1);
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
                source: source.into(),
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
async fn a_first_tab_replaced_during_the_launch_is_listed_again() -> Result<()> {
    let (client, calls) = start_fake().await?;
    let loaded = PageRefresh::default();
    client
        .open_in_first_tab("https://example.com/", &loaded)
        .await?;
    let attempt = ["root listTabs", "tab1 navigateTo"];
    assert_eq!(logged(&calls), [attempt, attempt].concat());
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

#[tokio::test]
async fn a_reinstall_releases_the_page_world_copies_first_and_marks_the_tabs_after() -> Result<()> {
    let (client, calls) = start_fake().await?;
    let refresh = PageRefresh {
        matches: vec!["https://www.youtube.com/*".to_owned()],
        injected_scripts: vec![Script {
            file: "youtube-page.js".to_owned(),
            source: "page".into(),
            copy: "youtube-page.js".to_owned(),
        }],
        swap: Arc::new(SwapSettings {
            injected_scripts: vec!["youtube-page.js".to_owned()],
            ..SwapSettings::default()
        }),
        ..PageRefresh::default()
    };
    client.reload_extension(&refresh).await?;
    assert_eq!(
        logged(&calls),
        [
            // The hook that gives new documents the ledger
            "root getProcess",
            "process getTarget",
            "parent evaluateJSAsync",
            // The open tab: its ledger, then the release of the file's copies
            "root listTabs",
            "tab1 getTarget",
            "console evaluateJSAsync",
            "console evaluateJSAsync",
            // The hook that gives content script contexts their ledger
            "root getProcess",
            "process getTarget",
            "parent evaluateJSAsync",
            // The runtime state to hand over
            "root getProcess",
            "process getTarget",
            "parent evaluateJSAsync",
            // The add-on's own pages, to be told apart after the install
            "root listAddons",
            // Its sidebars
            "root getProcess",
            "process getTarget",
            "parent evaluateJSAsync",
            // Its own tabs, none here
            "root getProcess",
            "process getTarget",
            "parent evaluateJSAsync",
            // The added host permissions
            "root getProcess",
            "process getTarget",
            "parent evaluateJSAsync",
            // The persisted menus
            "root getProcess",
            "process getTarget",
            "parent evaluateJSAsync",
            "root getRoot",
            "addons installTemporaryAddon",
            // The installed add-on's id, kept in the browser
            "root getProcess",
            "process getTarget",
            "parent evaluateJSAsync",
            // The pages the install left open
            "root listAddons",
            // The mark that keeps the refresh after the reload from adding a second copy
            "root listTabs",
            "tab1 getTarget",
            "console evaluateJSAsync",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_add_ons_tabs_are_listed_before_an_install_and_opened_again_after() -> Result<()> {
    let (client, calls) = start_fake().await?;
    if let Ok(mut log) = calls.lock() {
        log.push(HAS_OWN_TABS.to_owned());
    }
    client.reload_extension(&PageRefresh::default()).await?;
    let install = ["root getRoot", "addons installTemporaryAddon"];
    let expected = [
        &[HAS_OWN_TABS][..],
        &PARENT_EVALUATION,
        &PARENT_EVALUATION,
        &["root listAddons"],
        &PARENT_EVALUATION,
        &PARENT_EVALUATION,
        &PARENT_EVALUATION,
        &PARENT_EVALUATION,
        &install,
        &PARENT_EVALUATION,
        &PARENT_EVALUATION,
        &[REOPENED],
        &["root listAddons"],
    ]
    .concat();
    assert_eq!(logged(&calls), expected);
    Ok(())
}

#[tokio::test]
async fn a_restyled_tab_loses_the_add_ons_older_sheet() -> Result<()> {
    let (client, calls) = start_fake().await?;
    let refresh = PageRefresh {
        matches: vec!["https://www.youtube.com/*".to_owned()],
        style_sheets: vec![("youtube.css".to_owned(), "html {}".into())],
        entries: serde_json::from_value(json!([{
            "matches": ["https://www.youtube.com/*"],
            "css": ["youtube.css"],
        }]))?,
        ..PageRefresh::default()
    };
    assert_eq!(client.refresh_pages(&refresh).await?, 1);
    assert!(logged(&calls).ends_with(&PARENT_EVALUATION.map(str::to_owned)));
    Ok(())
}
