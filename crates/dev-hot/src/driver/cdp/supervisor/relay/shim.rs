//! The code the dev server puts in place: the relayed world's `chrome` shim and the background's
//! helpers that answer it.

mod dispatch;
mod page;
mod worker;

use std::fmt::Write;

use serde::Serialize;
use serde_json::Value;

use self::dispatch::DISPATCH;
use self::page::PAGE_SHIM;
use self::worker::{WORKER_HELPERS, WORKER_MESSAGING};
use crate::driver::cdp::supervisor::carry::mirror::report_changes;
use crate::driver::cdp::supervisor::relay::REGISTRATION_EVENT;
use crate::driver::cdp::worker_hooks::WORKER_HOOKS;
use crate::error::Result;
use crate::extension::refresh::I18N_FACTORY;

/// What the shim reads synchronously.
#[derive(Serialize)]
pub(in crate::driver::cdp::supervisor) struct ShimConfig<'config> {
    /// The extension's id.
    pub(in crate::driver::cdp::supervisor) id: &'config str,
    /// `chrome-extension://<id>/`.
    pub(in crate::driver::cdp::supervisor) origin: &'config str,
    /// The manifest as the extension reads it.
    pub(in crate::driver::cdp::supervisor) manifest: &'config Value,
    /// Every locale's messages, by locale.
    pub(in crate::driver::cdp::supervisor) locales: &'config Value,
    /// The locale the browser chose for the extension, when it told.
    pub(in crate::driver::cdp::supervisor) locale: Option<&'config str>,
    /// The process id of the dev server that serves the world, which tells another run whether
    /// the world was left behind.
    pub(in crate::driver::cdp::supervisor) server: u32,
}

/// The shim of one relayed world.
pub(in crate::driver::cdp::supervisor) fn page_shim(config: &ShimConfig<'_>) -> Result<String> {
    let config = serde_json::to_string(config)?;
    Ok(format!("{PAGE_SHIM}({config}, {I18N_FACTORY}, {DISPATCH})"))
}

/// Keeps an extension page's message listeners, so a relayed world's messages reach them.
pub(in crate::driver::cdp::supervisor) fn page_messaging() -> String {
    format!("{WORKER_MESSAGING}({DISPATCH});")
}

/// Defines the background's helpers, then follows `events` there and routes what the extension
/// sends the relayed `tabs` to their relayed worlds.
pub(in crate::driver::cdp::supervisor) fn worker_prelude<'path>(
    events: impl IntoIterator<Item = &'path str>,
    tabs: impl IntoIterator<Item = i64>,
) -> Result<String> {
    let registration = serde_json::to_string(REGISTRATION_EVENT)?;
    let tabs = serde_json::to_string(&tabs.into_iter().collect::<Vec<_>>())?;
    // The hooks come before the events are followed, so the dev server's listeners pass through
    // them like the extension's
    let mut prelude = format!(
        "{WORKER_HELPERS}({registration});{WORKER_MESSAGING}({DISPATCH});{WORKER_HOOKS}\
         globalThis.__devRelayTabs = new Set({tabs});{}",
        report_changes()
    );
    for path in events {
        // Writing into a String cannot fail
        write!(
            prelude,
            "__devRelayListen({});",
            serde_json::to_string(path)?
        )
        .ok();
    }
    Ok(prelude)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use serde_json::json;

    use crate::driver::cdp::supervisor::relay::shim::*;
    use crate::driver::cdp::supervisor::relay::PERMISSION_EVENTS;

    const TAB: i64 = 7;

    /// The rebuilt messages replace `getMessage` in a relayed world too, as bun runs it.
    #[test]
    fn a_relayed_world_keeps_what_a_script_puts_in_its_chrome() -> Result<()> {
        let manifest = json!({ "default_locale": "en" });
        let locales = json!({});
        let shim = page_shim(&ShimConfig {
            id: "a",
            origin: "chrome-extension://a/",
            manifest: &manifest,
            locales: &locales,
            locale: None,
            server: 1,
        })?;
        let probe = format!(
            "globalThis.__devRelay = () => {{}};{shim};chrome.i18n.getMessage = () => 'rebuilt';\
             console.log(chrome.i18n.getMessage('hello'), browser.i18n.getMessage('hello'));"
        );
        let output = Command::new("bun").args(["-e", &probe]).output()?;
        let answered = String::from_utf8_lossy(&output.stdout);
        assert_eq!(answered.trim(), "rebuilt rebuilt");
        Ok(())
    }

    #[test]
    fn the_prelude_follows_each_event_once() -> Result<()> {
        let prelude = worker_prelude(PERMISSION_EVENTS, [TAB])?;
        assert!(prelude.starts_with(WORKER_HELPERS));
        assert!(prelude.contains(WORKER_HOOKS));
        assert!(prelude.contains("new Set([7])"));
        assert!(prelude.ends_with(r#"__devRelayListen("permissions.onRemoved");"#));
        Ok(())
    }
}
