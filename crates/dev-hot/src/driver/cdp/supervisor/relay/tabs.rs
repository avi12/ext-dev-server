//! Telling which of the browser's tabs a relayed world is in.

use serde_json::{json, Value};

use crate::driver::cdp::supervisor::relay::outcome_in_worker;
use crate::driver::cdp::supervisor::wire::protocol::EvaluationReply;
use crate::driver::cdp::supervisor::Shared;

/// The ids of the open tabs whose address is `url`, as the background sees them.
const TABS_AT_URL: &str = "(async url => (await chrome.tabs.query({})).filter(tab => tab.url === url).map(tab => tab.id))";
/// The ids of the open tabs titled `title`, once the browser has caught up with a new title.
const TABS_TITLED: &str = r"(async title => {
  for (let attempt = 0; attempt < 20; attempt++) {
    const ids = (await chrome.tabs.query({})).filter(tab => tab.title === title).map(tab => tab.id);
    if (ids.length > 0) return ids;
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  return [];
})";
/// Titles the document `title` for a moment, answering the title it had.
const RETITLE: &str =
    "(title => { const previous = document.title; document.title = title; return previous; })";

/// The browser's id of the tab at `url` in session `session`, whose top frame's own context is
/// `top_page`: told by its address, or by a title it is given for a moment when another tab has
/// the same address.
pub(in crate::driver::cdp::supervisor) async fn tab_of(
    shared: &Shared,
    session: &str,
    url: &str,
    top_page: u64,
) -> Option<i64> {
    let ids_of = |outcome: Result<Value, String>| {
        outcome
            .ok()
            .and_then(|ids| serde_json::from_value::<Vec<i64>>(ids).ok())
    };
    let at_url = format!("{TABS_AT_URL}({})", serde_json::to_string(url).ok()?);
    let ids = ids_of(outcome_in_worker(shared, Ok(at_url)).await)?;
    if let [id] = ids.as_slice() {
        return Some(*id);
    }
    if ids.is_empty() {
        return None;
    }
    let token = serde_json::to_string(&format!("dev-server tab {session}")).ok()?;
    let retitle = |title: &str| json!({ "expression": format!("{RETITLE}({title})"), "contextId": top_page, "returnByValue": true });
    let reply = shared
        .call(session, "Runtime.evaluate", retitle(&token))
        .await
        .ok()?;
    let previous = serde_json::from_value::<EvaluationReply>(reply)
        .ok()?
        .outcome()
        .ok()?;
    let titled = format!("{TABS_TITLED}({token})");
    let ids = ids_of(outcome_in_worker(shared, Ok(titled)).await);
    let restore = retitle(&serde_json::to_string(&previous).ok()?);
    shared.notify(session, "Runtime.evaluate", &restore);
    match ids?.as_slice() {
        [id] => Some(*id),
        _ => None,
    }
}
