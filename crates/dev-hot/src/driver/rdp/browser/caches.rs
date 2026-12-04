//! Firefox keeps what a document or a content script read and hands it to the next request for the
//! same address: images in every process's cache, content scripts and stylesheets compiled in each
//! content process. Both are emptied, so the next request reads the rebuilt file.

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;

/// Empties the image cache of every process, and the add-on's caches in each content process.
const FORGET_EXPRESSION: &str = r#"(() => {
  ChromeUtils.clearResourceCache({ types: ["image"] });
  const inContentProcess = () => {
    const shared = Cu.getGlobalForObject(Services);
    const { ExtensionProcessScript } = ChromeUtils.importESModule("resource://gre/modules/ExtensionProcessScript.sys.mjs");
    for (const policy of shared.WebExtensionPolicy?.getActiveExtensions() ?? []) {
      if (!policy.temporarilyInstalled) continue;
      const extension = ExtensionProcessScript.getExtensionChild(policy.id);
      for (const cache of ["staticScripts", "dynamicScripts", "anonStaticScripts", "anonDynamicScripts", "authorCSS", "userCSS"]) {
        try {
          extension?.[cache]?.clear(-1);
        } catch (error) {
          Cu.reportError(error);
        }
      }
    }
  };
  Services.ppmm.loadProcessScript("data:," + encodeURIComponent(`(${inContentProcess})()`), false);
  return true;
})()"#;

/// Has every document and content script read the add-on's files from disk again.
pub(in crate::driver::rdp) async fn forget_files(connection: &Connection) -> Result<()> {
    value_in_parent(connection, FORGET_EXPRESSION).await?;
    Ok(())
}
