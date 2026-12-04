//! A copy of what a reload would drop, kept current by events alone, for a reload nobody tells the
//! dev server about: the extensions page's button, `runtime.reload`, an update. The extension's
//! contexts report their state as it changes (`hooks`), and what is open is read again when one
//! of its pages comes, goes or moves. A background under a new target id is a reloaded extension:
//! one woken from sleep keeps its id.

mod hooks;
pub(in crate::driver::cdp::supervisor) mod sheets;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::time::sleep;

pub(in crate::driver::cdp::supervisor) use self::hooks::report_changes;
use crate::continuity::state::RuntimeState;
use crate::driver::cdp::access::target::TargetKind;
use crate::driver::cdp::supervisor::carry::devtools;
use crate::driver::cdp::supervisor::carry::offscreen::{self, OffscreenDocument};
use crate::driver::cdp::supervisor::carry::pages::{self, OpenPages};
use crate::driver::cdp::supervisor::carry::{Carried, RESTORE_SESSION};
use crate::driver::cdp::supervisor::Shared;
use crate::error::Result;

/// What the extension's contexts call with their reports.
pub(in crate::driver::cdp::supervisor) const STATE_BINDING: &str = "__devState";
/// How soon after a page opens or moves what is open is read again.
const OPENED_SETTLE: Duration = Duration::from_millis(300);
/// How long after a page goes: a reload closes them all just before the new background starts,
/// and what was open then is what is to be kept.
const CLOSED_SETTLE: Duration = Duration::from_secs(1);

/// What one report of a context tells.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Report {
    Session {
        set: Map<String, Value>,
        removed: Vec<String>,
    },
    Runtime {
        state: RuntimeState,
    },
    Jobs {
        saved: Value,
    },
    /// A tab moved or was pinned.
    Tabs,
    /// Stylesheet files were inserted into documents.
    Inserted {
        insertion: sheets::Insertion,
    },
    /// Stylesheet files were taken out of documents.
    Removed {
        insertion: sheets::Insertion,
    },
}

/// The target a `Target.targetCreated` or `targetInfoChanged` event is about.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct TargetChange {
    target_info: ChangedTarget,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangedTarget {
    target_id: String,
    #[serde(rename = "type")]
    kind: TargetKind,
    url: String,
}

/// The target a `Target.targetDestroyed` event is about.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct TargetGone {
    target_id: String,
}

#[derive(Debug, Default)]
pub(in crate::driver::cdp::supervisor) struct Mirror {
    session: Map<String, Value>,
    runtime: Option<RuntimeState>,
    jobs: Option<Value>,
    pages: OpenPages,
    offscreen: Option<OffscreenDocument>,
    /// The tabs being inspected.
    inspected: Vec<String>,
    /// The stylesheet files the extension inserted.
    pub(in crate::driver::cdp::supervisor) insertions: sheets::Insertions,
    /// The extension's open documents, by target id, with their addresses.
    documents: HashMap<String, String>,
    /// The background's target id.
    background: Option<String>,
    /// Whether the next background to replace the running one is the dev server's own doing.
    is_reload_expected: bool,
    /// Counts the changes of what is open, so only the latest is read.
    changes: u64,
}

impl Mirror {
    /// The dev server is about to reload the extension, having saved what it holds.
    pub(super) fn expect_reload(&mut self) {
        self.is_reload_expected = true;
    }

    /// Whether the browser told that the target `id` shows a page of the extension.
    pub(in crate::driver::cdp::supervisor) fn is_own_document(&self, id: &str) -> bool {
        self.documents.contains_key(id)
    }

    fn apply_session(&mut self, set: Map<String, Value>, removed: &[String]) {
        for key in removed {
            self.session.remove(key);
        }
        self.session.extend(set);
    }

    /// What was reported, which the next background reports afresh.
    fn take_carried(&mut self) -> Carried {
        let session = std::mem::take(&mut self.session);
        Carried::new(
            Some(session).filter(|items| !items.is_empty()),
            self.runtime.take().filter(|runtime| !runtime.is_empty()),
            std::mem::take(&mut self.pages),
            self.offscreen.take(),
            self.jobs.take(),
        )
        .with_inspected(std::mem::take(&mut self.inspected))
    }
}

/// Follows a background attaching under `target`: under a new id the extension was reloaded, and
/// unless the dev server did it, what was reported is to be put back.
pub(in crate::driver::cdp::supervisor) fn on_background(shared: &Shared, target: &str) {
    let mut state = shared.state();
    let previous = state.mirror.background.replace(target.to_owned());
    let is_reloaded = previous.is_some_and(|previous| previous != target);
    if !is_reloaded {
        return;
    }
    let is_own_reload = std::mem::take(&mut state.mirror.is_reload_expected);
    // The dev server's own reload was saved from the running background
    let carried = state.mirror.take_carried();
    if is_own_reload {
        return;
    }
    // One still waiting to be put back is the fuller copy
    if state.carried.is_pending() {
        state.carried.rearm();
    } else {
        state.carried = carried;
    }
    state.is_reload_pending = true;
    if state.carried.is_pending() {
        tracing::info!("The extension was reloaded - carrying its state over");
    }
}

/// Takes in what one of the extension's contexts reported.
pub(in crate::driver::cdp::supervisor) fn on_report(
    shared: &Arc<Shared>,
    payload: &str,
) -> Result<()> {
    match serde_json::from_str(payload)? {
        Report::Session { set, removed } => shared.state().mirror.apply_session(set, &removed),
        Report::Runtime { state } => shared.state().mirror.runtime = Some(state),
        Report::Jobs { saved } => shared.state().mirror.jobs = Some(saved),
        Report::Tabs => read_open_later(shared, OPENED_SETTLE),
        Report::Inserted { insertion } => shared.state().mirror.insertions.add(insertion),
        Report::Removed { insertion } => shared.state().mirror.insertions.remove(&insertion),
    }
    Ok(())
}

pub(in crate::driver::cdp::supervisor) fn on_target(shared: &Arc<Shared>, change: TargetChange) {
    let ChangedTarget {
        target_id,
        kind,
        url,
    } = change.target_info;
    let is_worker = kind == TargetKind::ServiceWorker;
    let is_own_document = !is_worker && url.starts_with(&shared.extension.origin);
    if !is_own_document {
        return;
    }
    // Attaching changes a target too, and reading what is open attaches
    let attach = target_id.clone();
    let (is_same, sessions) = {
        let mut state = shared.state();
        let sessions: Vec<String> = state
            .documents
            .iter()
            .filter(|(_, attached)| **attached == target_id)
            .map(|(session, _)| session.clone())
            .collect();
        let previous = state.mirror.documents.insert(target_id, url.clone());
        (previous.is_some_and(|previous| previous == url), sessions)
    };
    if is_same {
        return;
    }
    // The browser attaches nobody to a toolbar popup, which needs what the others are handed
    let is_popup_missed = sessions.is_empty() && !shared.state().page_prelude.is_empty();
    if is_popup_missed {
        let parameters = json!({ "targetId": attach, "flatten": true });
        shared
            .connection
            .notify(None, "Target.attachToTarget", &parameters);
    }
    // A tab is attached before it has its address, so it is followed once it does
    for session in sessions {
        if let Err(error) = watch_page(shared, &session) {
            tracing::debug!("an extension page's changes are not followed: {error}");
        }
    }
    read_open_later(shared, OPENED_SETTLE);
}

pub(in crate::driver::cdp::supervisor) fn on_target_gone(shared: &Arc<Shared>, gone: &TargetGone) {
    let was_own = shared
        .state()
        .mirror
        .documents
        .remove(&gone.target_id)
        .is_some();
    if was_own {
        read_open_later(shared, CLOSED_SETTLE);
    }
}

/// Reads what is open once nothing has changed for `settle`.
pub(in crate::driver::cdp::supervisor) fn read_open_later(shared: &Arc<Shared>, settle: Duration) {
    let change = {
        let mut state = shared.state();
        state.mirror.changes += 1;
        state.mirror.changes
    };
    let shared = Arc::clone(shared);
    tokio::spawn(async move {
        sleep(settle).await;
        if let Err(error) = read_open(&shared, change).await {
            tracing::debug!("what is open was not read: {error}");
        }
    });
}

/// What is open, from a background that is awake: a sleeping one is not woken for it.
async fn read_open(shared: &Shared, change: u64) -> Result<()> {
    let worker = {
        let state = shared.state();
        let is_latest = state.mirror.changes == change;
        let is_awake = state.is_worker_ready && !state.is_reload_pending;
        state.worker.clone().filter(|_| is_latest && is_awake)
    };
    let Some(worker) = worker else {
        return Ok(());
    };
    let (pages, offscreen, inspected) = tokio::join!(
        pages::list(shared, &worker),
        offscreen::describe(shared, &worker),
        devtools::inspected(shared)
    );
    let (pages, offscreen, inspected) = (pages?, offscreen?, inspected?);
    let mut state = shared.state();
    // A reload may have replaced the background while it was asked
    let is_still_running = state.worker.as_ref() == Some(&worker);
    if is_still_running {
        state.mirror.pages = pages;
        state.mirror.offscreen = offscreen;
        state.mirror.inspected = inspected;
    }
    Ok(())
}

/// Has the open extension pages run `prelude` now, and those opened from now on run it first.
pub(in crate::driver::cdp::supervisor) fn set_page_prelude(shared: &Shared, prelude: String) {
    let sessions: Vec<String> = {
        let mut state = shared.state();
        let is_same = state.page_prelude == prelude;
        if is_same {
            return;
        }
        state.page_prelude = prelude;
        let own = state
            .documents
            .iter()
            .filter(|(_, target)| state.mirror.is_own_document(target));
        own.map(|(session, _)| session.clone()).collect()
    };
    for session in sessions {
        if let Err(error) = watch_page(shared, &session) {
            tracing::debug!("an extension page was not handed the rebuilt build: {error}");
        }
    }
}

/// Has an extension page report what it changes. With no background to hand the state to, it also
/// puts back what `storage.session` is missing.
pub(in crate::driver::cdp::supervisor) fn watch_page(shared: &Shared, session: &str) -> Result<()> {
    let (restored, prelude) = {
        let state = shared.state();
        let has_nothing = state.background.is_some() || state.mirror.session.is_empty();
        let restored = if has_nothing {
            String::new()
        } else {
            let items = serde_json::to_string(&state.mirror.session)?;
            format!("{};", RESTORE_SESSION.replace("__ITEMS__", &items))
        };
        (restored, state.page_prelude.clone())
    };
    let origin = serde_json::to_string(&shared.extension.origin)?;
    let source = format!(
        "if (location.href.startsWith({origin})) {{ {restored}{prelude};\n{} }}",
        report_changes()
    );
    shared.notify(
        session,
        "Runtime.addBinding",
        &json!({ "name": STATE_BINDING }),
    );
    // A binding reaches later documents, and the script is injected into them, only while these
    // are enabled
    shared.notify(session, "Runtime.enable", &json!({}));
    shared.notify(session, "Page.enable", &json!({}));
    let script = json!({ "source": source, "runImmediately": true });
    shared.notify(session, "Page.addScriptToEvaluateOnNewDocument", &script);
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::cdp::supervisor::carry::mirror::*;

    #[test]
    fn session_reports_are_merged_and_handed_over_once() -> Result<()> {
        let mut mirror = Mirror::default();
        for report in [
            json!({ "kind": "session", "set": { "a": 1, "b": 2 }, "removed": [] }),
            json!({ "kind": "session", "set": { "b": 3 }, "removed": ["a"] }),
        ] {
            if let Report::Session { set, removed } = serde_json::from_value(report)? {
                mirror.apply_session(set, &removed);
            }
        }
        assert_eq!(mirror.session.get("b"), Some(&json!(3)));
        assert_eq!(mirror.session.len(), 1);
        assert!(mirror.take_carried().is_pending());
        assert!(!mirror.take_carried().is_pending());
        Ok(())
    }
}
