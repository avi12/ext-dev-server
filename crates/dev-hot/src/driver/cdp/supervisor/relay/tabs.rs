//! Telling which of the browser's tabs a relayed world is in, without touching anything the page
//! can see. A tab whose frames were linked when a reload came is already known by the id the
//! extension told (`carry::identities`). Otherwise a frame in a process of its own belongs to the
//! tab of the page above it, and the page's tab is the one at its window and place in the tab
//! strip (`position`). A browser that tells no place has its tabs told apart by address and title,
//! alike ones by the order they are asked for, each taking an id no other has taken.

use serde::Deserialize;
use serde_json::json;

use crate::driver::cdp::access::http;
use crate::driver::cdp::access::target::CdpTarget;
use crate::driver::cdp::supervisor::relay::{outcome_in_worker, position};
use crate::driver::cdp::supervisor::Shared;

const TARGETS_PATH: &str = "/json/list";
/// The background's open tabs, as far as it can see them.
const OPEN_TABS: &str =
    "(async () => (await chrome.tabs.query({})).map(({ id, index, url, title, windowId }) => ({ id, index, url, title, windowId })))()";

/// One open tab, as the background sees it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenTab {
    id: i64,
    index: i64,
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    window_id: i64,
}

/// The page session the frame of `session` belongs to: the session itself, or the one of the page
/// above a frame in a process of its own.
fn page_session(shared: &Shared, session: &str) -> String {
    let state = shared.state();
    let mut current = session;
    while let Some(parent) = state.parents.get(current) {
        current = parent;
    }
    current.to_owned()
}

/// What `Browser.getWindowForTarget` answers.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowForTarget {
    window_id: i64,
}

/// The browser window `target_id` is in.
async fn window_of(shared: &Shared, target_id: &str) -> Option<i64> {
    let reply = shared
        .connection
        .call(
            None,
            "Browser.getWindowForTarget",
            json!({ "targetId": target_id }),
        )
        .await
        .ok()?;
    let window: WindowForTarget = serde_json::from_value(reply).ok()?;
    Some(window.window_id)
}

/// The tab among `tabs` by address and title alone, for a browser that tells no place.
fn told_apart(shared: &Shared, tabs: &[&OpenTab], target: &CdpTarget) -> Option<i64> {
    let state = shared.state();
    let at_address: Vec<&OpenTab> = tabs
        .iter()
        .copied()
        .filter(|tab| tab.url == target.url)
        .filter(|tab| !state.tab_ids.values().any(|taken| *taken == tab.id))
        .collect();
    // A title tells tabs at one address apart, unless it changed while they were read
    let titled: Vec<&OpenTab> = at_address
        .iter()
        .copied()
        .filter(|tab| tab.title == target.title)
        .collect();
    let candidates = if titled.is_empty() {
        at_address
    } else {
        titled
    };
    let mut alike: Vec<i64> = candidates.iter().map(|tab| tab.id).collect();
    alike.sort_unstable();
    let is_tied = alike.len() > 1;
    if is_tied {
        tracing::debug!(
            "{} tabs are alike - told apart by the order they were asked for",
            alike.len()
        );
    }
    alike.first().copied()
}

async fn look_up(shared: &Shared, page: &str) -> Option<i64> {
    let target_id = shared.state().documents.get(page).cloned()?;
    let list = http::get(&shared.endpoint, TARGETS_PATH).await.ok()?;
    let targets: Vec<CdpTarget> = serde_json::from_str(&list).ok()?;
    let target = targets
        .into_iter()
        .find(|target| target.id.0 == target_id)?;
    let (window, place, tabs) = tokio::join!(
        window_of(shared, &target_id),
        position::strip_index(shared, &target_id, &target.url),
        outcome_in_worker(shared, Ok(OPEN_TABS.to_owned())),
    );
    let window = window?;
    let tabs: Vec<OpenTab> = serde_json::from_value(tabs.ok()?).ok()?;
    let in_window: Vec<&OpenTab> = tabs.iter().filter(|tab| tab.window_id == window).collect();
    // The address is empty for a tab the extension may not read
    let at_place = in_window.iter().find(|tab| {
        let is_at_address = tab.url.is_empty() || tab.url == target.url;
        Some(tab.index) == place && is_at_address
    });
    match at_place {
        Some(tab) => Some(tab.id),
        None => told_apart(shared, &in_window, &target),
    }
}

/// Records the tab id the extension itself told of the frame of `session`.
pub(in crate::driver::cdp::supervisor) fn remember_tab(shared: &Shared, session: &str, id: i64) {
    let page = page_session(shared, session);
    shared.state().tab_ids.insert(page, id);
}

/// The browser's id of the tab the frame of `session` is in, asked once per tab.
pub(in crate::driver::cdp::supervisor) async fn tab_of(
    shared: &Shared,
    session: &str,
) -> Option<i64> {
    let page = page_session(shared, session);
    // Held until the id is recorded, so tabs that look alike are not given the same one
    let _one_at_a_time = shared.identifying.lock().await;
    if let Some(id) = shared.state().tab_ids.get(&page) {
        return Some(*id);
    }
    let id = look_up(shared, &page).await?;
    shared.state().tab_ids.insert(page, id);
    Some(id)
}
