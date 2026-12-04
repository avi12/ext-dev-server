//! The extension's open tabs, side panels and toolbar popup, which Chromium closes as it reloads
//! the extension (a window of nothing else keeps one of its tabs, on the new tab page). Tabs are
//! opened again in their places through `chrome.tabs`; a side panel opens only for a user's act,
//! which the protocol evaluates an extension page's call as; a popup that was open is opened with
//! `action.openPopup`.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::time::{timeout, Instant};

use crate::backoff::Backoff;
use crate::driver::cdp::access::http;
use crate::driver::cdp::access::target::{CdpTarget, TargetKind};
use crate::driver::cdp::protocol::CreatedTarget;
use crate::driver::cdp::supervisor::relay;
use crate::driver::cdp::supervisor::wire::protocol::Evaluate;
use crate::driver::cdp::supervisor::Shared;
use crate::driver::PAGE_REFRESH_TIMEOUT;
use crate::error::{Error, Result};

const TARGETS_PATH: &str = "/json/list";
/// A page of every extension that runs no script of its own, to call its APIs from.
const HELPER_PAGE: &str = "manifest.json";
const HELPER_READY: &str =
    "location.protocol === 'chrome-extension:' && typeof chrome.tabs?.create === 'function'";
const HELPER_RETRY: std::time::Duration = std::time::Duration::from_millis(250);

/// The extension's tabs, in the order of their windows' strips, and whether a popup or a side
/// panel is open.
const LIST_OPEN: &str = r#"(async () => {
  const own = chrome.runtime.getURL("");
  const contexts = await chrome.runtime.getContexts?.({ contextTypes: ["POPUP", "SIDE_PANEL"] }) ?? [];
  const isOpen = kind => contexts.some(({ contextType }) => contextType === kind);
  const tabs = (await chrome.tabs?.query({}) ?? [])
    .filter(tab => tab.url?.startsWith(own))
    .map(({ id, windowId, index, url, pinned, active }) => ({ id, windowId, index, url, pinned, active }));
  return { tabs, hasPopup: isOpen("POPUP"), hasPanels: isOpen("SIDE_PANEL") };
})()"#;

/// Opens the popup the toolbar button would.
const OPEN_POPUP: &str = "chrome.action.openPopup()";

/// In an extension page: the side panel it is, or null. It is a tab's own when the active tab's
/// option names it and the window's doesn't.
const DESCRIBE_PANEL: &str = r#"(async () => {
  if (await chrome.tabs?.getCurrent()) return null;
  const contexts = await chrome.runtime.getContexts?.({ contextTypes: ["SIDE_PANEL"], documentUrls: [location.href] });
  if (!contexts?.length) return null;
  const { id: windowId } = await chrome.windows.getCurrent();
  const path = location.pathname.slice(1) + location.search + location.hash;
  const [active] = await chrome.tabs.query({ windowId, active: true });
  const named = async target => (await chrome.sidePanel.getOptions(target)).path?.replace(/^\//, "");
  const isOwn = !!active && await named({ tabId: active.id }) === path && await named({}) !== path;
  return { windowId, tabId: isOwn ? active.id : null, path };
})()"#;

/// Opens each of the `__TABS__` that is no longer open, without giving its window the focus. One
/// the browser kept on another page, its window's last, is navigated back. Answers what failed.
const REOPEN_TABS: &str = r#"(async () => {
  const own = chrome.runtime.getURL("");
  const self = (await chrome.tabs.getCurrent())?.id;
  const open = (await chrome.tabs.query({})).filter(tab => tab.id !== self && tab.url?.startsWith(own));
  const failed = [];
  for (const { id, windowId, index, url, pinned, active } of __TABS__) {
    const already = open.findIndex(tab => tab.url === url);
    if (already !== -1) {
      open.splice(already, 1);
      continue;
    }
    try {
      const kept = await chrome.tabs.get(id).catch(() => null);
      if (kept) {
        await chrome.tabs.update(id, { url, pinned, ...(active ? { active } : {}) });
        continue;
      }
      const isWindowOpen = await chrome.windows.get(windowId).then(() => true, () => false);
      await chrome.tabs.create({ ...(isWindowOpen ? { windowId, index } : {}), url, pinned, active });
    } catch (error) {
      failed.push(url + ": " + error.message);
    }
  }
  return failed;
})()"#;

/// Opens the `__PANEL__`, setting a tab's own again first. No await comes before the opening, or
/// the user's act is spent.
const OPEN_PANEL: &str = r"(() => {
  const { windowId, tabId, path } = __PANEL__;
  if (tabId === null) return chrome.sidePanel.open({ windowId });
  chrome.sidePanel.setOptions({ tabId, path, enabled: true });
  return chrome.sidePanel.open({ tabId });
})()";

/// One tab showing a page of the extension.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExtensionTab {
    id: i64,
    window_id: i64,
    index: u32,
    url: String,
    #[serde(rename = "pinned")]
    is_pinned: bool,
    #[serde(rename = "active")]
    is_active: bool,
}

/// One open side panel.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SidePanel {
    window_id: i64,
    /// The tab it is the panel of, when it isn't its whole window's.
    tab_id: Option<i64>,
    /// Its page, from the extension's root.
    path: String,
}

/// What was open.
#[derive(Debug, Default)]
pub(super) struct OpenPages {
    tabs: Vec<ExtensionTab>,
    panels: Vec<SidePanel>,
    has_popup: bool,
}

impl OpenPages {
    pub(super) fn is_empty(&self) -> bool {
        self.tabs.is_empty() && self.panels.is_empty() && !self.has_popup
    }
}

/// What [`LIST_OPEN`] answers.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    tabs: Vec<ExtensionTab>,
    has_popup: bool,
    has_panels: bool,
}

/// A session of the browser-wide connection on a target opened or found for one purpose.
struct Attached {
    target: String,
    session: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttachReply {
    session_id: String,
}

async fn attach(shared: &Shared, target: String) -> Result<Attached> {
    let parameters = json!({ "targetId": target, "flatten": true });
    let reply = shared
        .connection
        .call(None, "Target.attachToTarget", parameters)
        .await?;
    let AttachReply { session_id } = serde_json::from_value(reply)?;
    Ok(Attached {
        target,
        session: session_id,
    })
}

fn detach(shared: &Shared, attached: &Attached) {
    let parameters = json!({ "sessionId": attached.session });
    shared
        .connection
        .notify(None, "Target.detachFromTarget", &parameters);
}

async fn side_panel_of(shared: &Shared, target: String) -> Result<Option<SidePanel>> {
    let attached = attach(shared, target).await?;
    let described = shared
        .evaluate(&attached.session, &Evaluate::new(DESCRIBE_PANEL))
        .await;
    detach(shared, &attached);
    Ok(serde_json::from_value(described?)?)
}

/// The side panels among the extension's open pages.
async fn side_panels(shared: &Shared) -> Result<Vec<SidePanel>> {
    let list = http::get(&shared.endpoint, TARGETS_PATH).await?;
    let targets: Vec<CdpTarget> = serde_json::from_str(&list)?;
    let mut panels = Vec::new();
    for target in targets {
        let is_own_page =
            target.kind == TargetKind::Page && target.url.starts_with(&shared.extension.origin);
        if !is_own_page {
            continue;
        }
        match side_panel_of(shared, target.id.0).await {
            Ok(panel) => panels.extend(panel),
            Err(error) => tracing::debug!("a page did not tell whether it is a panel: {error}"),
        }
    }
    Ok(panels)
}

/// A window's panel opens before a tab's own, which then shows over it on its tab.
fn window_panels_first(panels: &mut [SidePanel]) {
    panels.sort_by_key(|panel| panel.tab_id.is_some());
}

/// What is open, asked in the extension's context at `session`.
pub(super) async fn list(shared: &Shared, session: &str) -> Result<OpenPages> {
    let listed = shared.evaluate(session, &Evaluate::new(LIST_OPEN)).await?;
    let Listed {
        tabs,
        has_popup,
        has_panels,
    } = serde_json::from_value(listed)?;
    // Only a panel itself tells which it is
    let mut panels = if has_panels {
        side_panels(shared).await?
    } else {
        Vec::new()
    };
    window_panels_first(&mut panels);
    Ok(OpenPages {
        tabs,
        panels,
        has_popup,
    })
}

/// Opens a background tab on the extension's helper page and waits until its APIs answer.
async fn open_helper(shared: &Shared) -> Result<Attached> {
    let url = format!("{}{HELPER_PAGE}", shared.extension.origin);
    let parameters = json!({ "url": url, "background": true });
    let reply = shared
        .connection
        .call(None, "Target.createTarget", parameters)
        .await?;
    let CreatedTarget { target_id } = serde_json::from_value(reply)?;
    let attached = attach(shared, target_id).await?;
    let deadline = Instant::now() + PAGE_REFRESH_TIMEOUT;
    let mut backoff = Backoff::new(HELPER_RETRY);
    loop {
        let is_out_of_time = Instant::now() >= deadline;
        if is_out_of_time {
            break;
        }
        let ready = shared
            .evaluate(&attached.session, &Evaluate::new(HELPER_READY))
            .await;
        if matches!(ready, Ok(Value::Bool(true))) {
            return Ok(attached);
        }
        backoff.wait().await;
    }
    close(shared, &attached).await;
    Err(Error::Timeout("an extension page to open"))
}

async fn close(shared: &Shared, attached: &Attached) {
    let parameters = json!({ "targetId": attached.target });
    let closed = shared
        .connection
        .call(None, "Target.closeTarget", parameters)
        .await;
    if let Err(error) = closed {
        tracing::debug!("a helper tab stayed open: {error}");
    }
}

async fn reopen_tabs(shared: &Shared, session: &str, tabs: &[ExtensionTab]) -> Result<()> {
    let expression = REOPEN_TABS.replace("__TABS__", &serde_json::to_string(tabs)?);
    let failed = shared
        .evaluate(session, &Evaluate::new(&expression))
        .await?;
    let failed: Vec<String> = serde_json::from_value(failed)?;
    for tab in failed {
        tracing::warn!("a tab was not opened again: {tab}");
    }
    Ok(())
}

async fn open_panel(shared: &Shared, session: &str, panel: &SidePanel) -> Result<()> {
    let expression = OPEN_PANEL.replace("__PANEL__", &serde_json::to_string(panel)?);
    let evaluation = Evaluate::new(&expression).by_user();
    shared.evaluate(session, &evaluation).await?;
    Ok(())
}

async fn open_popup(shared: &Shared, session: &str) {
    let evaluation = Evaluate::new(OPEN_POPUP).by_user();
    if let Err(error) = shared.evaluate(session, &evaluation).await {
        tracing::warn!("the popup was not opened again: {error}");
    }
}

/// Opens `open` again: the tabs from the background, or with none from a helper page, then the side
/// panels from a helper page, which is closed again, and last the popup, which whatever opens
/// after it would close.
pub(super) async fn reopen(shared: &Shared, open: &OpenPages, has_background: bool) -> Result<()> {
    let OpenPages {
        tabs,
        panels,
        has_popup,
    } = open;
    if open.is_empty() {
        return Ok(());
    }
    let is_helper_needed = !has_background || !panels.is_empty();
    let has_worker_work = has_background && (!tabs.is_empty() || *has_popup);
    let worker = if has_worker_work {
        Some(relay::worker(shared).await?)
    } else {
        None
    };
    if let Some(worker) = worker.as_ref().filter(|_| !tabs.is_empty()) {
        reopen_tabs(shared, worker, tabs).await?;
    }
    if is_helper_needed {
        let helper = open_helper(shared).await?;
        let outcome = timeout(PAGE_REFRESH_TIMEOUT, async {
            let is_tab_left_to_helper = !has_background && !tabs.is_empty();
            if is_tab_left_to_helper {
                reopen_tabs(shared, &helper.session, tabs).await?;
            }
            for panel in panels {
                open_panel(shared, &helper.session, panel).await?;
            }
            Ok(())
        })
        .await;
        close(shared, &helper).await;
        outcome.unwrap_or(Err(Error::Timeout("the side panel to open")))?;
    }
    if let Some(worker) = worker.filter(|_| *has_popup) {
        open_popup(shared, &worker).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::cdp::supervisor::carry::pages::*;

    #[test]
    fn what_the_extension_tells_of_its_pages_is_read_and_written_back() -> Result<()> {
        let told = json!([{ "id": 1, "windowId": 2, "index": 3, "url": "u", "pinned": true, "active": false }]);
        let tabs: Vec<ExtensionTab> = serde_json::from_value(told.clone())?;
        assert_eq!(serde_json::to_value(tabs)?, told);
        let mut panels: Vec<SidePanel> = serde_json::from_value(json!([
            { "windowId": 2, "tabId": 1, "path": "own.html" },
            { "windowId": 2, "tabId": null, "path": "panel.html" }
        ]))?;
        window_panels_first(&mut panels);
        let order: Vec<Option<i64>> = panels.iter().map(|panel| panel.tab_id).collect();
        assert_eq!(order, [None, Some(1)]);
        Ok(())
    }
}
