//! A page's place in its window's tab strip. Only the browser's `tab` targets carry it, and only
//! attaching to one tells which page it holds, so that is done on a connection of its own, whose
//! sessions the supervisor never sees.

use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::driver::cdp::supervisor::wire::connection::{Connection, Event};
use crate::driver::cdp::supervisor::wire::protocol::{AttachedToTarget, ATTACHED_EVENT};
use crate::driver::cdp::supervisor::{browser_address, Shared};
use crate::error::Result;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TabTargets {
    target_infos: Vec<TabTarget>,
}

/// A `tab` target, with what the browser's own shell adds to it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TabTarget {
    target_id: String,
    #[serde(default)]
    url: String,
    embedder_data: Option<StripPlace>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StripPlace {
    tab_strip_index: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attached {
    session_id: String,
}

/// Whether the events queued so far include `session` attaching to the page `page`.
fn is_holding(events: &mut UnboundedReceiver<Event>, session: &str, page: &str) -> bool {
    let mut is_found = false;
    while let Ok(event) = events.try_recv() {
        let is_child = event.method == ATTACHED_EVENT && event.session.as_deref() == Some(session);
        if !is_child {
            continue;
        }
        let child = serde_json::from_value::<AttachedToTarget>(event.parameters);
        is_found |= child.is_ok_and(|child| child.target_info.target_id == page);
    }
    is_found
}

async fn find(shared: &Shared, page: &str, url: &str) -> Result<Option<i64>> {
    let address = browser_address(&shared.endpoint).await?;
    let (connection, mut events) = Connection::open(&address).await?;
    let filter = json!({ "filter": [{ "type": "tab" }] });
    let reply = connection.call(None, "Target.getTargets", filter).await?;
    let TabTargets { target_infos } = serde_json::from_value(reply)?;
    for tab in target_infos.into_iter().filter(|tab| tab.url == url) {
        let Some(index) = tab.embedder_data.and_then(|place| place.tab_strip_index) else {
            continue;
        };
        let parameters = json!({ "targetId": tab.target_id, "flatten": true });
        let reply = connection
            .call(None, "Target.attachToTarget", parameters)
            .await?;
        let Attached { session_id } = serde_json::from_value(reply)?;
        // The children attached already are reported before the reply
        let parameters =
            json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true });
        connection
            .call(Some(&session_id), "Target.setAutoAttach", parameters)
            .await?;
        if is_holding(&mut events, &session_id, page) {
            return Ok(Some(index));
        }
    }
    Ok(None)
}

/// The place of the page `page`, at `url`, in its window's tab strip, when the browser tells it.
pub(super) async fn strip_index(shared: &Shared, page: &str, url: &str) -> Option<i64> {
    find(shared, page, url).await.unwrap_or_else(|error| {
        tracing::debug!("a tab's place was not told: {error}");
        None
    })
}
