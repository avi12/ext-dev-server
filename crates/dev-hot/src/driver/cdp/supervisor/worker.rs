//! Which of the extension's service workers is its background. A browser may hold more than one
//! worker of the extension at once (Opera keeps a redundant one beside the live one, and a reload
//! leaves the old one until the new one activates), and a redundant worker has no `chrome` left, so
//! the background is the worker that starts while the dev server watches, or a running one that is
//! active - never simply the last one attached. A worker that was already starting when the dev
//! server joined has no `chrome` yet either, so it is asked again until it says which it is.

use crate::driver::cdp::protocol::ObjectReply;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::{sleep, timeout};

use crate::driver::cdp::supervisor::carry::mirror::{self, STATE_BINDING};
use crate::driver::cdp::supervisor::{relay, starts, Shared};
use crate::error::Result;

/// Which [`Phase`] a running worker is in.
const PHASE_CHECK: &str = r#"globalThis.serviceWorker?.state === "redundant" ? "redundant"
    : globalThis.chrome?.runtime?.id ? "active" : "starting""#;
/// How often a worker that is still starting is asked again.
const PHASE_RETRY: Duration = Duration::from_millis(50);
/// How long after the background is up what is open is read, past a reload's own reopening.
const WHAT_IS_OPEN_SETTLE: Duration = Duration::from_secs(3);
/// How long a starting worker may take to become active.
const PHASE_TIMEOUT: Duration = Duration::from_secs(5);

/// What a running worker of the extension is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Starting,
    Active,
    Redundant,
}

impl Phase {
    /// The phase in the reply to [`PHASE_CHECK`]; a worker that can't tell yet is starting.
    fn from_reply(reply: Value) -> Self {
        ObjectReply::value(reply).unwrap_or(Self::Starting)
    }
}

/// Follows one of the extension's workers as it attaches: a starting one is the background, ready
/// once its first pause is handled; a running one becomes the background only once it is active.
pub(super) fn on_attached(shared: &Arc<Shared>, session: &str, target: &str, is_starting: bool) {
    shared.notify(
        session,
        "Runtime.addBinding",
        &json!({ "name": STATE_BINDING }),
    );
    // A starting worker pauses as it starts, so the relayed events are followed in its first turn
    // and it wakes for them
    shared.notify(
        session,
        "Runtime.addBinding",
        &json!({ "name": relay::WORKER_BINDING }),
    );
    shared.instrument(session, true);
    if is_starting {
        // Before it runs, so its first statement finds what a reload dropped
        mirror::on_background(shared, target);
        shared.state().worker = Some(session.to_owned());
        return;
    }
    tokio::spawn(adopt_if_active(
        Arc::clone(shared),
        session.to_owned(),
        target.to_owned(),
    ));
}

/// Asks a running worker what it is until it is no longer starting; fails once it is gone.
async fn settled_phase(shared: &Shared, session: &str) -> Result<Phase> {
    loop {
        let parameters = json!({ "expression": PHASE_CHECK, "returnByValue": true });
        let reply = shared.call(session, "Runtime.evaluate", parameters).await?;
        let phase = Phase::from_reply(reply);
        let is_starting = phase == Phase::Starting;
        if !is_starting {
            return Ok(phase);
        }
        sleep(PHASE_RETRY).await;
    }
}

/// Makes a running worker the background once it is active.
async fn adopt_if_active(shared: Arc<Shared>, session: String, target: String) {
    let phase = timeout(PHASE_TIMEOUT, settled_phase(&shared, &session)).await;
    let is_active = matches!(phase, Ok(Ok(Phase::Active)));
    if !is_active {
        tracing::debug!("a worker of the extension that is not its background is left alone");
        return;
    }
    mirror::on_background(&shared, &target);
    // One that started while this one was being asked is the newer background
    shared.state().worker.get_or_insert_with(|| session.clone());
    ready(&shared, &session);
    // A replacement that ran before it was attached has no first pause to be finished at
    starts::stale::finish_reload(&shared);
    // The prelude alone, which hooks a background the dev server joined after its script ran
    let hooked = match relay::in_worker(&shared, "").await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(error),
        Err(error) => Err(error.to_string()),
    };
    if let Err(error) = hooked {
        tracing::debug!("the background was not hooked: {error}");
    } else {
        // Its listeners were added before the hooks, so they are found among its functions
        let kept = relay::adopt_listeners(&shared, &session).await;
        if let Err(error) = kept {
            tracing::debug!("the background's listeners were not found: {error}");
        }
    }
    if shared.restart.is_enabled() {
        record_requests(shared).await;
    }
}

/// Records the requests of a background the dev server joined after its script ran.
async fn record_requests(shared: Arc<Shared>) {
    let capture = shared
        .restart
        .capture()
        .and_then(|capture| Ok(capture + &shared.restart.report(STATE_BINDING)?));
    let capture = match capture {
        Ok(capture) => capture,
        Err(error) => {
            tracing::warn!("no job restarts after a reload: {error}");
            return;
        }
    };
    if let Err(error) = relay::in_worker(&shared, &capture).await {
        tracing::debug!("the background records no job request: {error}");
    }
}

/// The background's script is running: whoever waited for it may call into it.
pub(super) fn ready(shared: &Arc<Shared>, session: &str) {
    let waiters = {
        let mut state = shared.state();
        let is_background = state.worker.as_deref() == Some(session);
        if !is_background {
            return;
        }
        state.is_worker_ready = true;
        std::mem::take(&mut state.worker_waiters)
    };
    for waiter in waiters {
        waiter.send(session.to_owned()).ok();
    }
    // What was open before the dev server joined, or reopened since, is read once
    mirror::read_open_later(shared, WHAT_IS_OPEN_SETTLE);
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::cdp::supervisor::worker::Phase;

    #[test]
    fn a_worker_that_cannot_tell_yet_is_starting() {
        let answered = |value: &str| Phase::from_reply(json!({ "result": { "value": value } }));
        assert_eq!(answered("active"), Phase::Active);
        assert_eq!(answered("redundant"), Phase::Redundant);
        assert_eq!(answered("starting"), Phase::Starting);
        assert_eq!(Phase::from_reply(json!({ "result": {} })), Phase::Starting);
    }
}
