//! The add-on's own pages open in tabs. Firefox closes them as the add-on is installed again, so
//! they are listed before and opened again after. Desktop's go back into their windows from the
//! parent process, each in its place; a window of nothing else would close with them, and the last
//! window takes the browser along, so it holds a blank tab meanwhile. A phone's tabs belong to
//! the app, which opens one when asked on the add-on's behalf: the parent process asks as
//! `tabs.create` would, so an add-on without a background gets its tabs back too.

use serde::{Deserialize, Serialize};

use crate::driver::rdp::browser::process_script::{parent_console, value_in_parent};
use crate::driver::rdp::evaluate;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;

/// Where a desktop window holds a tab.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Place {
    window_index: usize,
    tab_index: usize,
    is_pinned: bool,
}

/// One of the add-on's open tabs; a phone's has no place the dev server can choose.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::rdp) struct OwnTab {
    url: String,
    is_selected: bool,
    place: Option<Place>,
}

/// The temporary add-on's tabs, after a blank tab is added to each desktop window holding only
/// those.
const LIST_EXPRESSION: &str = r#"(() => {
  const isOwn = uri => uri.scheme === "moz-extension"
    && Boolean(WebExtensionPolicy.getByHostname(uri.host)?.temporarilyInstalled);
  const found = [];
  const windows = [...Services.wm.getEnumerator("navigator:browser")];
  for (const [windowIndex, window] of windows.entries()) {
    const tabs = Array.from(window.gBrowser?.tabs ?? []);
    const listedBefore = found.length;
    for (const [tabIndex, tab] of tabs.entries()) {
      const uri = tab.linkedBrowser.currentURI;
      if (!isOwn(uri)) continue;
      const place = { windowIndex, tabIndex, isPinned: tab.pinned };
      found.push({ url: uri.spec, isSelected: tab.selected, place });
    }
    const isClosing = tabs.length > 0 && found.length - listedBefore === tabs.length;
    if (!isClosing) continue;
    const triggeringPrincipal = Services.scriptSecurityManager.getSystemPrincipal();
    window.gBrowser.addTab("about:blank", { triggeringPrincipal })
      .setAttribute("data-ext-dev-placeholder", "");
  }
  // A phone's app keeps each tab in a window of its own, the shown one active even under a popup
  for (const { browser, tab } of Services.wm.getEnumerator("navigator:geckoview")) {
    const uri = browser?.currentURI;
    if (uri && isOwn(uri)) found.push({ url: uri.spec, isSelected: Boolean(tab?.active), place: null });
  }
  return found;
})()"#;

/// Opens each of the desktop `__TABS__` that is no longer open, without giving its window the
/// focus, then drops the blank tabs that held their windows.
const REOPEN_EXPRESSION: &str = r#"(() => {
  const windows = [...Services.wm.getEnumerator("navigator:browser")];
  const open = windows.flatMap(window => Array.from(window.gBrowser?.tabs ?? []))
    .map(tab => tab.linkedBrowser.currentURI.spec);
  for (const { url, isSelected, place } of __TABS__) {
    const index = open.indexOf(url);
    if (index !== -1) {
      open.splice(index, 1);
      continue;
    }
    const { gBrowser } = windows[place.windowIndex] ?? windows[0];
    const triggeringPrincipal = Services.scriptSecurityManager.getSystemPrincipal();
    const tab = gBrowser.addTab(url, { triggeringPrincipal, tabIndex: place.tabIndex, pinned: place.isPinned });
    if (isSelected) gBrowser.selectedTab = tab;
  }
  for (const { gBrowser } of windows) {
    for (const tab of Array.from(gBrowser?.tabs ?? [])) {
      if (tab.hasAttribute("data-ext-dev-placeholder")) gBrowser.removeTab(tab);
    }
  }
  return true;
})()"#;

/// Opens each of the phone's `__TABS__` that is no longer open, the one that was shown last. The
/// app takes a moment to listen for a just installed add-on's requests.
const CREATE_EXPRESSION: &str = r#"(async () => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension) return false;
  const { GeckoViewTabBridge } = ChromeUtils.importESModule("resource://gre/modules/GeckoViewTab.sys.mjs");
  const { ExtensionParent } = ChromeUtils.importESModule("resource://gre/modules/ExtensionParent.sys.mjs");
  const { setTimeout } = ChromeUtils.importESModule("resource://gre/modules/Timer.sys.mjs");
  const create = async createProperties => {
    for (let attempt = 1; ; attempt++) {
      try {
        return await GeckoViewTabBridge.createNewTab({ extensionId: extension.id, createProperties });
      } catch (error) {
        if (attempt === 50) throw error;
        await new Promise(resolve => setTimeout(resolve, 100));
      }
    }
  };
  const open = [...Services.wm.getEnumerator("navigator:geckoview")].map(window => window.browser?.currentURI.spec);
  const tabs = __TABS__.sort((first, second) => first.isSelected - second.isSelected);
  for (const { url, isSelected } of tabs) {
    const index = open.indexOf(url);
    if (index !== -1) {
      open.splice(index, 1);
      continue;
    }
    const { browser } = await create({ url, active: isSelected });
    browser.fixupAndLoadURIString(url, { triggeringPrincipal: extension.principal });
    if (isSelected) {
      ExtensionParent.apiManager.global.mobileWindowTracker?.setTabActive(browser.documentGlobal ?? browser.ownerGlobal, true);
    }
  }
  return true;
})()"#;

/// The add-on's open tabs.
pub(in crate::driver::rdp) async fn list(connection: &Connection) -> Result<Vec<OwnTab>> {
    let listed = value_in_parent(connection, LIST_EXPRESSION).await?;
    Ok(serde_json::from_value(listed)?)
}

/// Opens the `listed` tabs again, over the add-on installed now.
pub(in crate::driver::rdp) async fn reopen(
    connection: &Connection,
    listed: Vec<OwnTab>,
) -> Result<()> {
    let (placed, phone): (Vec<OwnTab>, Vec<OwnTab>) =
        listed.into_iter().partition(|tab| tab.place.is_some());
    if !placed.is_empty() {
        let expression = REOPEN_EXPRESSION.replace("__TABS__", &serde_json::to_string(&placed)?);
        let console = parent_console(connection).await?;
        evaluate(connection, &console, &expression)
            .await?
            .checked()?;
    }
    if phone.is_empty() {
        return Ok(());
    }
    let expression = CREATE_EXPRESSION.replace("__TABS__", &serde_json::to_string(&phone)?);
    value_in_parent(connection, &expression).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::rdp::lifecycle::extension_tabs::*;

    #[test]
    fn a_phone_tab_has_no_place() -> Result<()> {
        let listed = json!([
            { "url": "a", "isSelected": true, "place": null },
            { "url": "b", "isSelected": false,
              "place": { "windowIndex": 0, "tabIndex": 2, "isPinned": true } },
        ]);
        let tabs: Vec<OwnTab> = serde_json::from_value(listed)?;
        let places: Vec<bool> = tabs.iter().map(|tab| tab.place.is_some()).collect();
        assert_eq!(places, [false, true]);
        Ok(())
    }
}
