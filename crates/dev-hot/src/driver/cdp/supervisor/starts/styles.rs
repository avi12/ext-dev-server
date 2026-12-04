//! Content stylesheets for documents that load after a swap. The browser gives each new document
//! the stylesheets it read as it loaded the extension, so the rebuilt ones are put in beside them
//! as the document commits.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::driver::cdp::supervisor::wire::protocol::EvaluationReply;
use crate::driver::cdp::supervisor::Shared;
use crate::error::{Error, Result};
use crate::extension::content_scripts::FrameUrl;

/// The isolated world the stylesheets are put in from, which is none of the extension's.
const WORLD: &str = "ext-dev-styles";

/// `Page.frameNavigated`.
#[derive(Debug, Deserialize)]
pub(in crate::driver::cdp::supervisor) struct FrameNavigated {
    frame: NavigatedFrame,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NavigatedFrame {
    id: String,
    parent_id: Option<String>,
    url: String,
}

/// What `Page.getFrameTree` answers, its root frame alone.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RootTree {
    frame_tree: Root,
}

#[derive(Deserialize)]
struct Root {
    frame: NavigatedFrame,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatedWorld {
    execution_context_id: u64,
}

/// The statement that puts the swapped stylesheets in a document now at `frame`, when they differ
/// from the loaded ones and any is for it.
fn statement(shared: &Shared, session: &str, frame: &NavigatedFrame) -> Result<Option<String>> {
    let state = shared.state();
    let Some(swapped) = state.swapped.as_ref() else {
        return Ok(None);
    };
    let is_unchanged = swapped.style_sheets == state.loaded.style_sheets;
    if is_unchanged {
        return Ok(None);
    }
    // A frame in a process of its own is the root of its session without being a tab's top
    let url = FrameUrl {
        url: &frame.url,
        parent_url: None,
        is_top: frame.parent_id.is_none() && !state.parents.contains_key(session),
    };
    let sheets = swapped.frame_scripts(url, Some(&state.access)).style_sheets;
    if sheets.is_empty() {
        return Ok(None);
    }
    let styles = swapped.style_expression_for(&sheets)?;
    // A document that just committed may have no root element yet
    Ok(Some(format!(
        "(() => {{ const put = () => {{ {styles} }}; if (document.documentElement) {{ put(); return; }} new MutationObserver((_, observer) => {{ if (!document.documentElement) return; observer.disconnect(); put(); }}).observe(document, {{ childList: true }}); }})()"
    )))
}

async fn put(shared: &Shared, session: &str, frame: &str, expression: &str) -> Result<()> {
    let world = json!({ "frameId": frame, "worldName": WORLD });
    let reply = shared
        .call(session, "Page.createIsolatedWorld", world)
        .await?;
    let CreatedWorld {
        execution_context_id,
    } = serde_json::from_value(reply)?;
    let parameters = json!({ "expression": expression, "contextId": execution_context_id });
    let reply = shared.call(session, "Runtime.evaluate", parameters).await?;
    let reply: EvaluationReply = serde_json::from_value(reply)?;
    reply
        .outcome()
        .map(|_value: Value| ())
        .map_err(Error::Protocol)
}

/// Puts the swapped stylesheets in a document `frame` committed to.
async fn restyle(shared: &Shared, session: &str, frame: &NavigatedFrame) {
    let expression = match statement(shared, session, frame) {
        Ok(Some(expression)) => expression,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!("a new document keeps the loaded stylesheets: {error}");
            return;
        }
    };
    if let Err(error) = put(shared, session, &frame.id, &expression).await {
        tracing::debug!("a new document keeps the loaded stylesheets: {error}");
    }
}

pub(in crate::driver::cdp::supervisor) fn on_navigated(
    shared: &Arc<Shared>,
    session: String,
    navigated: FrameNavigated,
) {
    let shared = Arc::clone(shared);
    tokio::spawn(async move { restyle(&shared, &session, &navigated.frame).await });
}

/// A new tab can commit its first document before its page events are on, which only its load
/// then tells of.
pub(in crate::driver::cdp::supervisor) fn on_content_loaded(shared: &Arc<Shared>, session: String) {
    if shared.state().swapped.is_none() {
        return;
    }
    let shared = Arc::clone(shared);
    tokio::spawn(async move {
        let reply = shared.call(&session, "Page.getFrameTree", json!({})).await;
        let tree = reply.and_then(|reply| Ok(serde_json::from_value::<RootTree>(reply)?));
        match tree {
            Ok(RootTree { frame_tree }) => restyle(&shared, &session, &frame_tree.frame).await,
            Err(error) => tracing::debug!("a new document's frame was not read: {error}"),
        }
    });
}
