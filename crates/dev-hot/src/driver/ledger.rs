//! The ledger: what each copy of the extension's scripts leaves running in one world, recorded as
//! it goes, so an old copy is released in one call, with no cleanup code of its own and no scan of
//! the page's heap (seconds on `YouTube`). A copy is told apart by the script URL of the code that
//! called: a loaded copy runs from the extension's origin, a copy the dev server hands a page from
//! its file tagged with the build (`Script::copy`).
//!
//! It records event listeners on any target, observers, timers and animation frames, broadcast
//! channels and sockets, the extension's event listeners and ports, and the globals a copy
//! overwrites (restored to what they were). In the page's own world only the extension's calls are
//! recorded; in an isolated world, which runs nothing else, calls from code with no file (the
//! relay, the browser) count for the copy that started last.

use serde::Serialize;
use serde_json::json;

use self::script::INSTALL;
use crate::continuity::swap::ReplayEvent;
use crate::error::Result;
use crate::extension::content_scripts::World;
use crate::extension::refresh::BUILD_QUERY;

/// The symbol a world keeps its ledger under.
const LEDGER_KEY: &str = "ext-dev-server.ledger";
/// Where a world keeps its ledger.
macro_rules! ledger {
    () => {
        r#"globalThis[Symbol.for("ext-dev-server.ledger")]"#
    };
}
const LEDGER: &str = ledger!();
/// True in a world that keeps a ledger.
pub(crate) const PRESENCE: &str = concat!("Boolean(", ledger!(), ")");
/// How long a replayed event still reaches a listener its copy adds late (after an `await`).
const REPLAY_WINDOW_MS: u32 = 5000;
/// What the ledger's code calls itself, so its own stack frames are skipped.
pub(crate) const LEDGER_URL: &str = "ext-dev-server-ledger.js";
/// What Firefox names the add-on's own page-world code in a stack, which has no script URL.
const UNNAMED_COPY: &str = "<anonymous code>";
/// The protocols of the documents content scripts reach. The browser's own pages are none of them,
/// and wrapping their globals can break them: Edge's error reporting there recurses until the
/// stack overflows, which leaves `edge://extensions` blank.
const WEB_PROTOCOLS: &[&str] = &[
    "http:", "https:", "file:", "ftp:", "about:", "data:", "blob:",
];

mod script;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LedgerConfig<'config> {
    key: &'static str,
    origin: Option<&'config str>,
    is_isolated: bool,
    globals: &'config [String],
    #[serde(rename = "self")]
    self_url: &'static str,
    build: &'static str,
    unnamed: Option<Unnamed<'config>>,
    /// The only protocols to install under, or any.
    protocols: Option<&'static [&'static str]>,
}

/// The add-on's copies a stack names with no script URL: `frame` is what it names them, `file` the
/// file they count for, or every file when `None`.
#[derive(Serialize)]
struct Unnamed<'config> {
    frame: &'static str,
    file: Option<&'config str>,
}

/// Installs the ledger in a world of `world`'s kind unless it has one. `origin` is the extension's
/// (`chrome-extension://<id>/`) when known, else any extension's scripts count; `globals` are the
/// dotted paths restored when the copy that overwrote them is released.
pub(crate) fn install(origin: Option<&str>, world: World, globals: &[String]) -> Result<String> {
    install_with(&world_config(origin, world, globals))
}

/// [`install`] for the page's own world, as a script every new document of a tab runs: one tab
/// goes between web pages and the browser's own, so the script itself stays out of the latter.
pub(crate) fn install_in_web_documents(origin: &str, globals: &[String]) -> Result<String> {
    install_with(&LedgerConfig {
        protocols: Some(WEB_PROTOCOLS),
        ..world_config(Some(origin), World::Main, globals)
    })
}

fn world_config<'config>(
    origin: Option<&'config str>,
    world: World,
    globals: &'config [String],
) -> LedgerConfig<'config> {
    LedgerConfig {
        key: LEDGER_KEY,
        origin,
        is_isolated: world == World::Isolated,
        globals,
        self_url: LEDGER_URL,
        build: BUILD_QUERY,
        unnamed: None,
        protocols: None,
    }
}

/// Installs the ledger in a page's own world where the add-on's own copies run with no script URL
/// (Firefox names them `<anonymous code>`): their calls count for `unnamed_file`, the add-on's one
/// page-world file, or for every file when it has several.
pub(crate) fn install_unnamed(globals: &[String], unnamed_file: Option<&str>) -> Result<String> {
    install_with(&LedgerConfig {
        unnamed: Some(Unnamed {
            frame: UNNAMED_COPY,
            file: unnamed_file,
        }),
        ..world_config(None, World::Main, globals)
    })
}

fn install_with(config: &LedgerConfig<'_>) -> Result<String> {
    let config = serde_json::to_string(config)?;
    Ok(format!(
        "{}\n//# sourceURL={LEDGER_URL}",
        INSTALL.replace("__CONFIG__", &config)
    ))
}

/// Calls the ledger's `method` with `arguments`; `null` in a world without one.
fn call(method: &str, arguments: &serde_json::Value) -> Result<String> {
    let arguments = serde_json::to_string(arguments)?;
    Ok(format!(
        "(ledger => ledger ? ledger.{method}(...{arguments}) : null)({LEDGER})"
    ))
}

/// Releases every copy of `file` (of every file when none is given) but `keep`; how many things it
/// shut down, or `null` in a world without a ledger.
pub(crate) fn release(file: Option<&str>, keep: Option<&str>) -> Result<String> {
    call("release", &json!([file, keep]))
}

/// Tells the ledger the copy `copy` starts now, so calls from code with no file count for it.
pub(crate) fn begin(copy: &str) -> Result<String> {
    call("begin", &json!([copy]))
}

/// Whether a copy of `file` runs in the world.
pub(crate) fn has(file: &str) -> Result<String> {
    call("has", &json!([file]))
}

/// Fires `event` at the listeners the copy `copy` added for it, and for a while at those it adds
/// later. A world without a ledger gets the event dispatched for real.
pub(crate) fn replay(copy: &str, event: &ReplayEvent) -> Result<String> {
    let target = event.target.global();
    let arguments = serde_json::to_string(&json!([copy, target, event.kind, REPLAY_WINDOW_MS]))?;
    let kind = serde_json::to_string(&event.kind)?;
    Ok(format!(
        "(ledger => ledger ? ledger.replay(...{arguments}) : {target}.dispatchEvent(new CustomEvent({kind}, {{ bubbles: true }})))({LEDGER})"
    ))
}

/// Removes every element matching one of `selectors`; nothing when there are none.
pub(crate) fn cleanup(selectors: &[String]) -> Result<Option<String>> {
    if selectors.is_empty() {
        return Ok(None);
    }
    let selector = serde_json::to_string(&selectors.join(", "))?;
    Ok(Some(format!(
        "(() => {{ for (const element of document.querySelectorAll({selector})) element.remove(); }})()"
    )))
}

#[cfg(test)]
mod tests {
    use crate::continuity::swap::ReplayTarget;
    use crate::driver::ledger::*;

    #[test]
    fn the_config_is_written_into_the_ledger() -> Result<()> {
        let globals = ["fetch".to_owned()];
        let page = install(Some("chrome-extension://abc/"), World::Main, &globals)?;
        assert!(page.contains(r#""origin":"chrome-extension://abc/","isIsolated":false"#));
        assert!(LEDGER.contains(LEDGER_KEY) && PRESENCE.contains(LEDGER));
        assert!(page.contains(r#""globals":["fetch"]"#));
        assert!(page.ends_with("//# sourceURL=ext-dev-server-ledger.js"));
        assert!(!page.contains("__CONFIG__"));
        let isolated = install(None, World::Isolated, &[])?;
        assert!(isolated.contains(r#""origin":null,"isIsolated":true"#));
        Ok(())
    }

    #[test]
    fn calls_quote_their_arguments() -> Result<()> {
        assert!(release(Some("a\"b.js"), None)?.contains(r#"ledger.release(...["a\"b.js",null])"#));
        assert!(release(None, Some("x.js?ext-dev-build=1"))?
            .contains(r#"release(...[null,"x.js?ext-dev-build=1"])"#));
        let event = ReplayEvent {
            script: "a.js".to_owned(),
            target: ReplayTarget::Document,
            kind: "yt-navigate-finish".to_owned(),
        };
        let replayed = replay("a.js?ext-dev-build=1", &event)?;
        assert!(replayed.contains(
            r#"replay(...["a.js?ext-dev-build=1","document","yt-navigate-finish",5000])"#
        ));
        assert!(replayed.contains(r#"document.dispatchEvent(new CustomEvent("yt-navigate-finish""#));
        Ok(())
    }

    #[test]
    fn cleanup_joins_the_selectors_into_one_query() -> Result<()> {
        assert_eq!(cleanup(&[])?, None);
        let selectors = ["[data-a]".to_owned(), ".b".to_owned()];
        let expression = cleanup(&selectors)?.unwrap_or_default();
        assert!(expression.contains(r#"document.querySelectorAll("[data-a], .b")"#));
        Ok(())
    }
}
