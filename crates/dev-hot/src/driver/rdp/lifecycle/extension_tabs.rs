//! The add-on's own pages open in tabs. Firefox closes them as the add-on is installed again, so
//! they are listed before and opened again after, each in its place. A window of nothing else
//! would close with them, and the last window takes the browser along, so it holds a blank tab
//! meanwhile.

use crate::driver::rdp::browser::process_script::parent_console;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::{evaluate, field};
use crate::error::{Error, Result};

/// The temporary add-on's tabs as JSON text, after a blank tab is added to each window holding
/// only those. A phone's windows have no `gBrowser`, and no tabs are listed there.
const LIST_EXPRESSION: &str = r#"(() => {
  const found = [];
  const windows = [...Services.wm.getEnumerator("navigator:browser")];
  for (const [windowIndex, window] of windows.entries()) {
    const tabs = Array.from(window.gBrowser?.tabs ?? []);
    const listedBefore = found.length;
    for (const [tabIndex, tab] of tabs.entries()) {
      const uri = tab.linkedBrowser.currentURI;
      if (uri.scheme !== "moz-extension") continue;
      if (!WebExtensionPolicy.getByHostname(uri.host)?.temporarilyInstalled) continue;
      found.push({ windowIndex, tabIndex, url: uri.spec, isSelected: tab.selected });
    }
    const isClosing = tabs.length > 0 && found.length - listedBefore === tabs.length;
    if (!isClosing) continue;
    const triggeringPrincipal = Services.scriptSecurityManager.getSystemPrincipal();
    window.gBrowser.addTab("about:blank", { triggeringPrincipal })
      .setAttribute("data-ext-dev-placeholder", "");
  }
  return JSON.stringify(found);
})()"#;

/// Opens each of the `__TABS__` that is no longer open, without giving its window the focus, then
/// drops the blank tabs that held their windows.
const REOPEN_EXPRESSION: &str = r#"(() => {
  const windows = [...Services.wm.getEnumerator("navigator:browser")];
  const open = windows.flatMap(window => Array.from(window.gBrowser?.tabs ?? []))
    .map(tab => tab.linkedBrowser.currentURI.spec);
  for (const { windowIndex, tabIndex, url, isSelected } of __TABS__) {
    const index = open.indexOf(url);
    if (index !== -1) {
      open.splice(index, 1);
      continue;
    }
    const { gBrowser } = windows[windowIndex] ?? windows[0];
    const triggeringPrincipal = Services.scriptSecurityManager.getSystemPrincipal();
    const tab = gBrowser.addTab(url, { triggeringPrincipal, tabIndex });
    if (isSelected) gBrowser.selectedTab = tab;
  }
  for (const { gBrowser } of windows) {
    for (const tab of Array.from(gBrowser?.tabs ?? [])) {
      if (tab.hasAttribute("data-ext-dev-placeholder")) gBrowser.removeTab(tab);
    }
  }
  return true;
})()"#;

/// The listing of no tabs.
const NO_TABS: &str = "[]";

async fn evaluate_in_parent(
    connection: &mut Connection,
    expression: &str,
) -> Result<Option<String>> {
    let console = parent_console(connection).await?;
    let reply = evaluate(connection, &console, expression).await?;
    if let Some(thrown) = field(&reply, "exceptionMessage") {
        return Err(Error::Protocol(thrown.to_owned()));
    }
    Ok(field(&reply, "result").map(str::to_owned))
}

/// The add-on's open tabs, if it has any.
pub(in crate::driver::rdp) async fn list(connection: &mut Connection) -> Result<Option<String>> {
    let tabs = evaluate_in_parent(connection, LIST_EXPRESSION).await?;
    Ok(tabs.filter(|tabs| tabs != NO_TABS))
}

/// Opens the `listed` tabs again.
pub(in crate::driver::rdp) async fn reopen(
    connection: &mut Connection,
    listed: &str,
) -> Result<()> {
    let expression = REOPEN_EXPRESSION.replace("__TABS__", listed);
    evaluate_in_parent(connection, &expression).await?;
    Ok(())
}
