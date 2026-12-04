//! Swaps the rebuilt background into the running service worker, so the extension is never
//! reloaded and no open tab is cut off from it. What the old script left running is shut down
//! first: its extension event listeners, found among the worker's live functions, and its timers.
//! The new script then gets the `onInstalled` a reload would have fired, unless the project turns
//! it off.

use crate::driver::cdp::protocol::{
    EvaluateParams, Method, NoParams, ScriptSource, ScriptSourceParams,
};
use crate::driver::cdp::session::Session;
use crate::error::Result;
use crate::extension::refresh::Script;
use serde_json::Value;

/// Called on the array of the worker's live functions; tells how many listeners it removed.
pub(super) const REMOVE_LISTENERS_FUNCTION: &str = r#"function () {
  // A world a reload cut off throws on reading its extension APIs, which hold nothing live anyway
  const safely = (read, fallback) => {
    try {
      return read();
    } catch {
      return fallback;
    }
  };
  // Opera's own APIs, such as its sidebar, live under `opr`
  const namespaces = [globalThis.chrome, globalThis.opr].flatMap(api =>
    safely(() => Object.values(api).concat(Object.values(api.storage ?? {})), []));
  const events = namespaces
    .flatMap(namespace => safely(() => Object.entries(namespace ?? {}), []))
    .filter(([name, event]) => name.startsWith("on") && safely(() => typeof event?.hasListener === "function", false))
    .map(([, event]) => event);
  // Some objects inherit from Function.prototype without being callable
  // The dev server's own listeners outlive every copy
  const listeners = this.filter(listener => typeof listener === "function" && !listener.isDevServerOwn);
  let removed = 0;
  for (const event of events) {
    for (const listener of listeners) {
      if (safely(() => event.hasListener(listener), false)) {
        safely(() => event.removeListener(listener));
        removed++;
      }
    }
  }
  return removed;
}"#;
/// Whether the worker runs the manifest's background script, rather than being another of the
/// extension's workers.
const IS_BACKGROUND: &str = r"(() => {
  const script = chrome.runtime.getManifest().background?.service_worker;
  return Boolean(script) && new URL(script, `${location.origin}/`).href === location.href;
})()";
/// A worker's timer ids count up from one, and only its scripts set them.
const CLEAR_TIMERS: &str = r"(() => {
  const last = setTimeout(() => {}, 0);
  for (let id = 1; id <= last; id++) {
    clearTimeout(id);
    clearInterval(id);
  }
})()";
const FIRE_INSTALLED_FUNCTION: &str = r#"function () {
  const details = { reason: "update", previousVersion: chrome.runtime.getManifest().version };
  for (const listener of this.filter(listener => typeof listener === "function")) {
    if (chrome.runtime.onInstalled.hasListener(listener)) {
      listener(details);
    }
  }
}"#;
/// Draws the icon the extension last set for every tab, now read from the rebuilt files, or the
/// manifest's when it set none or its own no longer draws.
const REDRAW_ICON: &str = r"(async () => {
  const manifest = chrome.runtime.getManifest();
  const built = { path: manifest.action?.default_icon ?? manifest.icons };
  const draw = details => (chrome.action.setIcon.ofBrowser ?? chrome.action.setIcon).call(chrome.action, details);
  const shown = globalThis.__devIcon;
  if (!shown) return draw(built);
  await draw(shown).catch(() => draw(built));
})()";

/// What the extension's running background was loaded with.
pub(in crate::driver::cdp) struct RunningBackground {
    /// What the probe answered there.
    pub(in crate::driver::cdp) state: Value,
    /// The text of each script asked for, in the order asked.
    pub(in crate::driver::cdp) sources: Vec<String>,
}

impl Session {
    /// What `probe` answers in the worker at `url`, and its scripts, if it is the extension's
    /// background, whose scripts are served from `script_urls`.
    pub(in crate::driver::cdp) async fn running_background(
        url: &str,
        ownership: &str,
        script_urls: &[String],
        probe: &str,
    ) -> Result<Option<RunningBackground>> {
        let Some(mut session) = Self::open_background(url, ownership).await? else {
            return Ok(None);
        };
        let outcome = session.read_background(script_urls, probe).await;
        session.close().await;
        outcome
    }

    async fn read_background(
        &mut self,
        script_urls: &[String],
        probe: &str,
    ) -> Result<Option<RunningBackground>> {
        let state = self
            .evaluated(&EvaluateParams::by_value(probe))
            .await?
            .value
            .filter(Value::is_object);
        let Some(state) = state else {
            return Ok(None);
        };
        self.call(Method::DebuggerEnable, &NoParams {}).await?;
        let mut sources = Vec::with_capacity(script_urls.len());
        for script_url in script_urls {
            let script = self.scripts.iter().find(|script| script.url == *script_url);
            let Some(script_id) = script.map(|script| script.script_id.clone()) else {
                return Ok(None);
            };
            let parameters = ScriptSourceParams {
                script_id: &script_id,
            };
            let reply = self
                .call(Method::DebuggerGetScriptSource, &parameters)
                .await?;
            let ScriptSource { script_source } = serde_json::from_value(reply)?;
            sources.push(script_source);
        }
        Ok(Some(RunningBackground { state, sources }))
    }

    /// An open session on the context at `url`, if `ownership` is true there.
    async fn open_extension_worker(url: &str, ownership: &str) -> Result<Option<Self>> {
        let mut session = Self::open(url).await?;
        let reply = session
            .evaluated(&EvaluateParams::by_value(ownership))
            .await?;
        let is_extension = reply.value == Some(true.into());
        if is_extension {
            return Ok(Some(session));
        }
        session.close().await;
        Ok(None)
    }

    /// The same as [`Self::open_extension_worker`], on the extension's background alone.
    async fn open_background(url: &str, ownership: &str) -> Result<Option<Self>> {
        let Some(mut session) = Self::open_extension_worker(url, ownership).await? else {
            return Ok(None);
        };
        let reply = session
            .evaluated(&EvaluateParams::by_value(IS_BACKGROUND))
            .await?;
        let is_background = reply.value == Some(true.into());
        if is_background {
            return Ok(Some(session));
        }
        session.close().await;
        Ok(None)
    }

    /// Swaps `background` into the worker at `url` if it is the extension's; tells whether it was.
    pub(in crate::driver::cdp) async fn swap_background(
        url: &str,
        background: &Script,
        ownership: &str,
        is_installed_fired: bool,
    ) -> Result<bool> {
        let Some(mut session) = Self::open_background(url, ownership).await? else {
            return Ok(false);
        };
        let removed = session
            .call_on_functions(REMOVE_LISTENERS_FUNCTION, None)
            .await?;
        let removed = removed.as_ref().and_then(Value::as_u64).unwrap_or_default();
        tracing::debug!("removed {removed} listener(s) from the background");
        session.release_background().await?;
        session
            .evaluated(&EvaluateParams::by_value(CLEAR_TIMERS))
            .await?;
        session
            .evaluated(&EvaluateParams::by_reference(&background.source))
            .await?;
        if is_installed_fired {
            session
                .call_on_functions(FIRE_INSTALLED_FUNCTION, None)
                .await?;
        }
        session.close().await;
        Ok(true)
    }

    /// What the awaited `probe` answers in the context at `url`, if it is the extension's.
    pub(in crate::driver::cdp) async fn probe(
        url: &str,
        ownership: &str,
        probe: &str,
    ) -> Result<Option<bool>> {
        let Some(mut session) = Self::open_extension_worker(url, ownership).await? else {
            return Ok(None);
        };
        let reply = session.evaluated(&EvaluateParams::awaited(probe)).await;
        session.close().await;
        Ok(Some(reply?.value == Some(true.into())))
    }

    /// Draws the rebuilt icons on the toolbar from the worker at `url`, if it is the
    /// extension's; tells whether it was.
    pub(in crate::driver::cdp) async fn redraw_icon(url: &str, ownership: &str) -> Result<bool> {
        let Some(mut session) = Self::open_background(url, ownership).await? else {
            return Ok(false);
        };
        session
            .evaluated(&EvaluateParams::awaited(REDRAW_ICON))
            .await?;
        session.close().await;
        Ok(true)
    }
}
