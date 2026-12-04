//! The windows showing the add-on's sidebar. Firefox closes it as the add-on is installed again
//! and opens it by itself only where the manifest leaves `open_at_install` on.

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;

/// The indexes of the windows whose sidebar is the temporary add-on's.
const LIST_EXPRESSION: &str = r#"(() => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension) return [];
  const { ExtensionCommon } = ChromeUtils.importESModule("resource://gre/modules/ExtensionCommon.sys.mjs");
  const id = `${ExtensionCommon.makeWidgetId(extension.id)}-sidebar-action`;
  return [...Services.wm.getEnumerator("navigator:browser")].flatMap(({ SidebarController }, index) =>
    SidebarController?.isOpen && SidebarController.currentID === id ? [index] : []);
})()"#;

/// Shows the add-on's sidebar again in the `__WINDOWS__` where it is no longer shown, unless the
/// new build has none.
const REOPEN_EXPRESSION: &str = r#"(async () => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension?.manifest.sidebar_action) return false;
  const { ExtensionCommon } = ChromeUtils.importESModule("resource://gre/modules/ExtensionCommon.sys.mjs");
  const id = `${ExtensionCommon.makeWidgetId(extension.id)}-sidebar-action`;
  const windows = [...Services.wm.getEnumerator("navigator:browser")];
  for (const index of __WINDOWS__) {
    const controller = windows[index]?.SidebarController;
    if (controller && !(controller.isOpen && controller.currentID === id)) await controller.show(id);
  }
  return true;
})()"#;

/// The windows showing the add-on's sidebar, by index; none on a phone, which has no sidebar.
pub(in crate::driver::rdp) async fn list(connection: &Connection) -> Result<Vec<usize>> {
    let windows = value_in_parent(connection, LIST_EXPRESSION).await?;
    Ok(serde_json::from_value(windows)?)
}

/// Shows the sidebar again in the `listed` windows.
pub(in crate::driver::rdp) async fn reopen(
    connection: &Connection,
    listed: &[usize],
) -> Result<()> {
    if listed.is_empty() {
        return Ok(());
    }
    let expression = REOPEN_EXPRESSION.replace("__WINDOWS__", &serde_json::to_string(listed)?);
    value_in_parent(connection, &expression).await?;
    Ok(())
}
