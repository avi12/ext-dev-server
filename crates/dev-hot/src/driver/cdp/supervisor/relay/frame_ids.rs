//! What the extension calls a frame it was never linked to. The protocol names no extension frame
//! id, but the browser's own trace of a frame asking it something carries the frame's tree node
//! id, which is that id. The frame's isolated world asks something the page can't see, while a
//! trace on a connection of its own listens.

use std::collections::BTreeSet;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

use crate::driver::cdp::supervisor::wire::connection::{Connection, Event};
use crate::driver::cdp::supervisor::wire::protocol::Evaluate;
use crate::driver::cdp::supervisor::{browser_address, Shared};
use crate::error::{Error, Result};

/// A question the browser itself answers, with no prompt and nothing the page can see. A secure
/// context asks for its media devices; another for its databases, or, with an opaque origin, which
/// has none, for notifications, which an insecure context is refused unasked.
const QUESTION: &str = "(async () => { if (isSecureContext) { await navigator.mediaDevices.enumerateDevices(); return; } try { await indexedDB.databases(); } catch { await Notification.requestPermission(); } })()";
/// The trace categories those questions show up in.
const CATEGORIES: [&str; 2] = ["content", "navigation"];
const DATA_EVENT: &str = "Tracing.dataCollected";
const COMPLETE_EVENT: &str = "Tracing.tracingComplete";
/// How long a stopped trace may take to hand over what it holds.
const TRACE_TIMEOUT: Duration = Duration::from_secs(10);

/// The browser's trace of one of the [`QUESTION`]s.
#[derive(Deserialize)]
enum Answered {
    #[serde(rename = "WebContentsImpl::CheckMediaAccessPermission")]
    MediaDevices,
    #[serde(rename = "WebContentsImpl::NotifyStorageAccessed")]
    Databases,
    #[serde(rename = "RenderFrameHostImpl::IsInactiveAndDisallowActivation")]
    Notifications,
}

#[derive(Deserialize)]
struct TraceEvent {
    /// Read only to leave out every other event.
    #[serde(rename = "name")]
    _answered: Answered,
    args: TraceArguments,
}

#[derive(Deserialize)]
struct TraceArguments {
    render_frame_host: TracedFrame,
}

#[derive(Deserialize)]
struct TracedFrame {
    frame_tree_node_id: i64,
    url: String,
}

#[derive(Deserialize)]
struct Collected {
    value: Vec<Value>,
}

fn without_fragment(url: &str) -> &str {
    url.split_once('#').map_or(url, |(address, _)| address)
}

/// Adds the ids the events of `parameters` give a frame at `url`.
fn collect(parameters: Value, url: &str, found: &mut BTreeSet<i64>) -> Result<()> {
    let Collected { value } = serde_json::from_value(parameters)?;
    let frames = value
        .into_iter()
        // Most events of these categories are of other kinds
        .filter_map(|event| serde_json::from_value::<TraceEvent>(event).ok())
        .map(|event| event.args.render_frame_host)
        .filter(|frame| without_fragment(&frame.url) == without_fragment(url));
    found.extend(frames.map(|frame| frame.frame_tree_node_id));
    Ok(())
}

async fn drain(events: &mut UnboundedReceiver<Event>, url: &str) -> Result<BTreeSet<i64>> {
    let mut found = BTreeSet::new();
    while let Some(event) = events.recv().await {
        match event.method.as_str() {
            DATA_EVENT => collect(event.parameters, url, &mut found)?,
            COMPLETE_EVENT => return Ok(found),
            _ => {}
        }
    }
    Err(Error::Protocol("the trace ended early".to_owned()))
}

async fn trace(
    shared: &Shared,
    session: &str,
    context_id: u64,
    url: &str,
) -> Result<BTreeSet<i64>> {
    let address = browser_address(&shared.endpoint).await?;
    let (connection, mut events) = Connection::open(&address).await?;
    let parameters = json!({
        "transferMode": "ReportEvents",
        "traceConfig": { "includedCategories": CATEGORIES, "excludedCategories": ["*"] },
    });
    connection.call(None, "Tracing.start", parameters).await?;
    let asked = shared
        .evaluate(session, &Evaluate::new(QUESTION).in_context(context_id))
        .await;
    connection.call(None, "Tracing.end", json!({})).await?;
    let found = timeout(TRACE_TIMEOUT, drain(&mut events, url))
        .await
        .map_err(|_elapsed| Error::Timeout("the trace to end"))?;
    asked?;
    found
}

/// The extension's id of the frame at `url` whose isolated world is `context_id`; `None` when the
/// browser can't trace now, or frames alike in address were traced together.
pub(in crate::driver::cdp::supervisor) async fn frame_of(
    shared: &Shared,
    session: &str,
    context_id: u64,
    url: &str,
) -> Option<i64> {
    // The browser records one trace at a time
    let _one_at_a_time = shared.identifying.lock().await;
    match trace(shared, session, context_id, url).await {
        Ok(found) if found.len() == 1 => found.first().copied(),
        Ok(found) => {
            tracing::debug!("a frame's id was not told apart among {}", found.len());
            None
        }
        Err(error) => {
            tracing::debug!("a frame's id was not traced: {error}");
            None
        }
    }
}
