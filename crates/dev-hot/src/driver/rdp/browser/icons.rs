//! The toolbar button, page action and sidebar icons. Each is an address Firefox, or the app on
//! Android, loads once, so every one the add-on shows is given a new query and drawn again.

use serde_json::Value;

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;

const REDRAW_EXPRESSION: &str = r#"(() => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.id === __OWN_ADDON__)?.extension;
  if (!extension) return false;
  const { apiManager } = ChromeUtils.importESModule("resource://gre/modules/ExtensionParent.sys.mjs").ExtensionParent;
  const query = "?ext-dev=" + Date.now();
  const renamed = value => {
    if (typeof value === "string") return value.startsWith("moz-extension:") ? value.split("?")[0] + query : value;
    if (Array.isArray(value)) return value.map(renamed);
    if (!value || typeof value !== "object") return value;
    return Object.fromEntries(Object.entries(value).map(([key, entry]) => [key, renamed(entry)]));
  };
  const redraw = (holder, update) => {
    if (!holder?.globals?.icon) return;
    holder.globals.icon = renamed(holder.globals.icon);
    update(holder);
  };
  const { global } = apiManager;
  // Desktop answers with the API holding the action, Android with the action itself
  const button = global.browserActionFor?.(extension);
  redraw(button?.action ?? button, action => action.updateOnChange(null));
  redraw(global.pageActionFor?.(extension)?.action, action => {
    for (const window of Services.wm.getEnumerator("navigator:browser")) action.updateOnChange(window.gBrowser.selectedTab);
  });
  redraw(global.sidebarActionFor?.(extension), sidebar => sidebar.updateOnChange(null));
  return true;
})()"#;

/// Draws the add-on's rebuilt icons; tells whether there was an add-on to draw them for.
pub(in crate::driver::rdp) async fn redraw(connection: &Connection) -> Result<bool> {
    let drawn = value_in_parent(connection, REDRAW_EXPRESSION).await?;
    Ok(drawn == Value::Bool(true))
}
