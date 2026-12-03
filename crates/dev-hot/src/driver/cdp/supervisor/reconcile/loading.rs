//! Frames still loading when they would be relayed. The browser may yet run the extension's own
//! scripts in such a document (those it hadn't reached when the extension reloaded), so it is
//! relayed only once it has loaded and still has no world of the extension's: a frame never runs
//! both the browser's copy and a relayed one.

use futures_util::future::join_all;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::time::sleep;

use crate::driver::cdp::supervisor::{reconcile, Shared};

/// How often a loading document is asked again, and how many times at most.
const LOAD_CHECK_INTERVAL: Duration = Duration::from_millis(250);
const LOAD_CHECKS: u32 = 120;
/// How long after loading the browser may still run a document's idle scripts.
const IDLE_SCRIPTS_GRACE: Duration = Duration::from_millis(500);
const READY_STATE: &str = "document.readyState";
const COMPLETE: &str = "complete";

/// The documents a pass left to be relayed once loaded: the session and the frame's own context.
#[derive(Default)]
pub(super) struct Loading(Mutex<Vec<(String, u64)>>);

impl Loading {
    pub(super) fn wait_for(&self, session: &str, page: u64) {
        let mut documents = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        documents.push((session.to_owned(), page));
    }

    fn take(&self) -> Vec<(String, u64)> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Whether the document whose own context is `page` has loaded, or is gone.
async fn is_settled(shared: &Shared, session: &str, page: u64) -> bool {
    let parameters = json!({ "expression": READY_STATE, "contextId": page, "returnByValue": true });
    let Ok(reply) = shared.call(session, "Runtime.evaluate", parameters).await else {
        return true;
    };
    let state = reply.pointer("/result/value").and_then(Value::as_str);
    state.is_none_or(|state| state == COMPLETE)
}

async fn settle_all(shared: &Shared, documents: &[(String, u64)]) {
    // Every document waits on its own load, so the slowest one sets the pace, not their sum
    join_all(documents.iter().map(|(session, page)| async move {
        for _ in 0..LOAD_CHECKS {
            if is_settled(shared, session, *page).await {
                break;
            }
            sleep(LOAD_CHECK_INTERVAL).await;
        }
    }))
    .await;
    sleep(IDLE_SCRIPTS_GRACE).await;
}

/// Once every document `loading` holds has loaded, brings the open frames in line again.
pub(super) fn after_loading(shared: &Arc<Shared>, loading: &Loading) {
    let documents = loading.take();
    if documents.is_empty() {
        return;
    }
    let shared = Arc::clone(shared);
    tokio::spawn(async move {
        settle_all(&shared, &documents).await;
        let pass: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(reconcile::run(
            Arc::clone(&shared),
            "a page finished loading",
            None,
        ));
        pass.await;
    });
}
