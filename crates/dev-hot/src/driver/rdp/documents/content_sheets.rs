//! The stylesheets of the add-on's content scripts. Firefox cascades them after the page's own, so
//! the copy the server adds to a document loses to every declaration the older sheet still holds:
//! that sheet is removed from each document holding a copy of its file.

use crate::driver::rdp::browser::process_script::parent_console;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::{evaluate, field};
use crate::error::{Error, Result};

/// Runs once in every content process: only privileged code can remove another sheet's rules.
const REMOVE_EXPRESSION: &str = r#"(() => {
  const script = `
    const addon = WebExtensionPolicy.getActiveExtensions().find(policy => policy.temporarilyInstalled);
    for (const window of addon ? Services.ww.getWindowEnumerator() : []) {
      for (const copy of window.document.querySelectorAll("style[data-ext-dev-style]")) {
        try {
          const url = addon.getURL(copy.getAttribute("data-ext-dev-style"));
          window.windowUtils.removeSheetUsingURIString(url, window.windowUtils.AUTHOR_SHEET);
        } catch {
          // The document never had this sheet, or lost it already
        }
      }
    }
  `;
  Services.ppmm.loadProcessScript("data:," + encodeURIComponent(script), false);
  return true;
})()"#;

/// Removes the add-on's own sheet of every file a document was handed a newer copy of.
pub(in crate::driver::rdp) async fn remove_replaced(connection: &mut Connection) -> Result<()> {
    let console = parent_console(connection).await?;
    let reply = evaluate(connection, &console, REMOVE_EXPRESSION).await?;
    if let Some(thrown) = field(&reply, "exceptionMessage") {
        return Err(Error::Protocol(thrown.to_owned()));
    }
    Ok(())
}
