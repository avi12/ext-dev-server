//! Swaps the rebuilt background into the running service worker, so the extension is never
//! reloaded and no open tab is cut off from it. What the old script left running is shut down
//! first: its extension event listeners, found among the worker's live functions, and its timers.
//! The new script then gets the `onInstalled` a reload would have fired, unless the project turns
//! it off.

use crate::driver::cdp::protocol::{
    CompileScriptParams, CompiledScript, EvaluateParams, LexicalScopeNames, Method, NoParams,
    ScriptSource, ScriptSourceParams,
};
use crate::driver::cdp::session::Session;
use crate::error::{Error, Result};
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
  const built = { path: globalThis.__devBuiltIcon ?? manifest.action?.default_icon ?? manifest.icons };
  const draw = details => (chrome.action.setIcon.ofBrowser ?? chrome.action.setIcon).call(chrome.action, details);
  const shown = globalThis.__devIcon;
  if (!shown) return draw(built);
  await draw(shown).catch(() => draw(built));
})()";

/// `source` in a function of its own, where its declarations shadow the ones an earlier copy left
/// in the global scope instead of failing on them. `this` stays the global scope.
pub(in crate::driver::cdp::session) fn in_own_scope(source: &str) -> String {
    format!("(function () {{{source}\n}}).call(globalThis);")
}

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

    /// The text a swap evaluates for `source`. The global scope refuses a second `let`, `const`
    /// or `class` of one name, so once the worker holds any, the new copy gets a scope of its own.
    /// One that doesn't parse is an error, found before anything of the old copy is released.
    async fn swappable_source(&mut self, source: &str) -> Result<String> {
        // Both questions are the runtime agent's, which answers only once enabled
        self.call(Method::RuntimeEnable, &NoParams {}).await?;
        let reply = self
            .call(Method::RuntimeGlobalLexicalScopeNames, &NoParams {})
            .await?;
        let LexicalScopeNames { names } = serde_json::from_value(reply)?;
        let source = if names.is_empty() {
            source.to_owned()
        } else {
            in_own_scope(source)
        };
        let parameters = CompileScriptParams {
            expression: &source,
            source_url: "",
            should_persist_script: false,
        };
        let reply = self.call(Method::RuntimeCompileScript, &parameters).await?;
        let CompiledScript { exception_details } = serde_json::from_value(reply)?;
        if let Some(details) = exception_details {
            return Err(Error::Protocol(format!(
                "it doesn't parse, so the old copy keeps running: {} (line {})",
                details.exception.description,
                details.line_number + 1
            )));
        }
        Ok(source)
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
        let source = session.swappable_source(&background.source).await?;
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
            .evaluated(&EvaluateParams::by_reference(&source))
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

#[cfg(test)]
mod tests {
    use crate::driver::cdp::session::worker::in_own_scope;

    #[test]
    fn the_scope_keeps_the_directive_first_and_closes_after_a_last_comment() {
        let wrapped = in_own_scope("\"use strict\";\n//# sourceURL=a.js");
        assert_eq!(
            wrapped,
            "(function () {\"use strict\";\n//# sourceURL=a.js\n}).call(globalThis);"
        );
    }
}
