//! What Chromium drops when it reloads the extension, saved from the one being replaced and put
//! back into the one that replaces it: `storage.session` and the alarms (before the new
//! background's first statement), the rest of the state its APIs list (`continuity::state`), its
//! open tabs, side panels and popup (`pages`), its offscreen document (`offscreen`), and what it
//! calls each linked frame, which a relayed world can't be told afterwards (`identities`). A
//! reload the dev server didn't make is carried from what was reported until then (`mirror`).

mod devtools;
mod identities;
pub(super) mod mirror;
mod offscreen;
mod pages;

use std::collections::HashMap;

use serde_json::{Map, Value};
use tokio::time::sleep;

pub(super) use self::identities::FrameIdentity;
use self::offscreen::OffscreenDocument;
use self::pages::OpenPages;
use crate::continuity::state::{RuntimeState, SAVE_EXPRESSION, SETTLE_TIME};
use crate::driver::cdp::supervisor::relay::{self, extension_pages};
use crate::driver::cdp::supervisor::wire::protocol::Evaluate;
use crate::driver::cdp::supervisor::Shared;
use crate::error::{Error, Result};

/// The session storage of the context it runs in.
const SAVE_SESSION: &str =
    "(async () => await globalThis.chrome?.storage?.session?.get(null) ?? {})()";
/// Sets `__ITEMS__` ahead of the new build's first read, and marks them as handed over.
const SESSION_PRELUDE: &str = ";globalThis.chrome?.storage?.session?.set(__ITEMS__); \
     globalThis.__devSessionCarried = true;";
/// Sets what of `__ITEMS__` the new background is missing, when no prelude handed them over.
pub(super) const RESTORE_SESSION: &str = r"(async () => {
  const session = globalThis.chrome?.storage?.session;
  if (!session || globalThis.__devSessionCarried) return null;
  const items = __ITEMS__;
  const present = await session.get(Object.keys(items));
  await session.set(Object.fromEntries(Object.entries(items).filter(([key]) => !(key in present))));
  return null;
})()";

/// What one reload drops, until it is put back.
#[derive(Debug, Default)]
pub(super) struct Carried {
    session: Option<Map<String, Value>>,
    runtime: Option<RuntimeState>,
    pages: OpenPages,
    offscreen: Option<OffscreenDocument>,
    /// The tabs whose `DevTools` window the reload closes.
    inspected: Vec<String>,
    /// The running jobs of a reload nobody announced; the dev server's own restarts them itself.
    jobs: Option<Value>,
    /// Whether a starting background already took its statements.
    is_prelude_given: bool,
}

impl Carried {
    fn new(
        session: Option<Map<String, Value>>,
        runtime: Option<RuntimeState>,
        pages: OpenPages,
        offscreen: Option<OffscreenDocument>,
        jobs: Option<Value>,
    ) -> Self {
        Self {
            session,
            runtime,
            pages,
            offscreen,
            inspected: Vec::new(),
            jobs,
            is_prelude_given: false,
        }
    }

    pub(super) fn with_inspected(self, inspected: Vec<String>) -> Self {
        Self { inspected, ..self }
    }

    /// Whether anything still waits to be put back.
    fn is_pending(&self) -> bool {
        let has_state = self.session.is_some() || self.runtime.is_some() || self.jobs.is_some();
        let has_windows = !self.pages.is_empty() || !self.inspected.is_empty();
        has_state || self.offscreen.is_some() || has_windows
    }

    /// Has the next background take the statements again, the one that took them being replaced.
    fn rearm(&mut self) {
        self.is_prelude_given = false;
    }

    /// The statements that set `storage.session` and the alarms as the new background starts,
    /// handed out once.
    pub(super) fn prelude(&mut self) -> Result<String> {
        if std::mem::replace(&mut self.is_prelude_given, true) {
            return Ok(String::new());
        }
        let mut prelude = match &self.session {
            Some(items) => SESSION_PRELUDE.replace("__ITEMS__", &serde_json::to_string(items)?),
            None => String::new(),
        };
        if let Some(runtime) = &self.runtime {
            prelude.push_str(&runtime.alarm_prelude()?);
        }
        Ok(prelude)
    }
}

/// The value `expression` gives in `session`, or none with the reason logged.
async fn read<T: serde::de::DeserializeOwned>(
    shared: &Shared,
    session: &str,
    expression: &str,
    what: &str,
) -> Option<T> {
    let value = shared.evaluate(session, &Evaluate::new(expression)).await;
    match value.and_then(|value| Ok(serde_json::from_value(value)?)) {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!("{what} could not be saved, so a reload drops it: {error}");
            None
        }
    }
}

/// The context to save from: the background, or with none one of the extension's open pages, and
/// whether it is the background.
async fn source(shared: &Shared) -> Option<(String, bool)> {
    let has_background = shared.state().background.is_some();
    if has_background {
        return match relay::worker(shared).await {
            Ok(session) => Some((session, true)),
            Err(error) => {
                tracing::warn!("nothing is carried over the reload: {error}");
                None
            }
        };
    }
    let pages = extension_pages(shared).await.unwrap_or_default();
    pages.into_iter().next().map(|session| (session, false))
}

/// Saves what a reload of the dev server's is about to drop, from the stale background at `old`
/// when given.
pub(super) async fn save(shared: &Shared, old: Option<String>) {
    {
        let mut state = shared.state();
        state.mirror.expect_reload();
        // A background that never got what the last reload dropped holds less than that
        if state.carried.is_pending() {
            state.carried.rearm();
            return;
        }
    }
    let found = match old {
        Some(session) => Some((session, true)),
        None => source(shared).await,
    };
    let Some((session, is_background)) = found else {
        return;
    };
    let items: Option<Map<String, Value>> =
        read(shared, &session, SAVE_SESSION, "storage.session").await;
    let items = items.filter(|items| !items.is_empty());
    let runtime: Option<RuntimeState> =
        read(shared, &session, SAVE_EXPRESSION, "the runtime state").await;
    let open = pages::list(shared, &session).await.unwrap_or_else(|error| {
        tracing::warn!("the extension's open pages are not brought back: {error}");
        OpenPages::default()
    });
    let offscreen = offscreen::describe(shared, &session)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!("the offscreen document will not be made again: {error}");
            None
        });
    let inspected = devtools::inspected(shared).await.unwrap_or_else(|error| {
        tracing::warn!("DevTools windows are not opened again: {error}");
        Vec::new()
    });
    // Last, since it holds back the old background's message listeners
    let frames = if is_background {
        identities::learn(shared, &session).await
    } else {
        HashMap::new()
    };
    let mut state = shared.state();
    state.frames.extend(frames);
    let runtime = runtime.filter(|runtime| !runtime.is_empty());
    state.carried = Carried::new(items, runtime, open, offscreen, None).with_inspected(inspected);
}

async fn restore_in_background(
    shared: &Shared,
    session_items: Option<Map<String, Value>>,
    runtime: Option<RuntimeState>,
) -> Result<()> {
    let is_nothing_carried = session_items.is_none() && runtime.is_none();
    if is_nothing_carried {
        return Ok(());
    }
    let worker = relay::worker(shared).await?;
    if let Some(items) = session_items {
        let expression = RESTORE_SESSION.replace("__ITEMS__", &serde_json::to_string(&items)?);
        shared
            .evaluate(&worker, &Evaluate::new(&expression))
            .await?;
    }
    let Some(runtime) = runtime else {
        return Ok(());
    };
    sleep(SETTLE_TIME).await;
    let expression = runtime.restore_expression()?;
    let refused = shared
        .evaluate(&worker, &Evaluate::new(&expression))
        .await?;
    let refused: Vec<String> = serde_json::from_value(refused)?;
    for item in refused {
        tracing::warn!("not carried over the reload: {item}");
    }
    Ok(())
}

async fn make_offscreen(shared: &Shared, saved: &OffscreenDocument) -> Result<()> {
    let worker = relay::worker(shared).await?;
    offscreen::make(shared, &worker, saved).await
}

async fn restart_jobs(shared: &Shared, saved: &Value) -> Result<()> {
    let expression = shared.restart.restore(saved)?;
    relay::in_worker(shared, &expression)
        .await?
        .map_err(Error::Protocol)?;
    Ok(())
}

/// Puts what was kept into the reloaded extension, once.
pub(super) async fn restore(shared: &Shared) {
    let (carried, has_background) = {
        let mut state = shared.state();
        (
            std::mem::take(&mut state.carried),
            state.background.is_some(),
        )
    };
    let Carried {
        session,
        runtime,
        pages,
        offscreen,
        inspected,
        jobs,
        is_prelude_given: _,
    } = carried;
    if has_background {
        let restored = restore_in_background(shared, session, runtime).await;
        if let Err(error) = restored {
            tracing::warn!("the runtime state was not put back: {error}");
        }
        if let Some(saved) = offscreen {
            if let Err(error) = make_offscreen(shared, &saved).await {
                tracing::warn!("the offscreen document was not made again: {error}");
            }
        }
        // The state first, which the jobs may rely on
        if let Some(saved) = jobs {
            if let Err(error) = restart_jobs(shared, &saved).await {
                tracing::warn!("the running jobs could not be started again: {error}");
            }
        }
    }
    if let Err(error) = pages::reopen(shared, &pages, has_background).await {
        tracing::warn!("the extension's pages were not opened again: {error}");
    }
    devtools::reopen(shared, &inspected).await;
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::cdp::supervisor::carry::*;

    #[test]
    fn the_prelude_is_handed_over_once_until_asked_again() -> Result<()> {
        let items: Map<String, Value> = serde_json::from_value(json!({ "k": null }))?;
        let mut carried = Carried::new(Some(items), None, OpenPages::default(), None, None);
        assert!(carried.prelude()?.contains(r#"session?.set({"k":null});"#));
        assert_eq!(carried.prelude()?, "");
        carried.rearm();
        assert_ne!(carried.prelude()?, "");
        Ok(())
    }
}
