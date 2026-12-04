//! The add-on's `_locales`, which Firefox reads as it installs it: the tables it looks messages up
//! in are rewritten in the parent process and in every content process, so the contexts already
//! open and those made later answer the rebuilt ones.

use serde_json::Value;

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::{Error, Result};
use crate::extension::refresh::PageRefresh;

/// Rewrites the temporary add-on's messages with `__LOCALES__`, by `_locales` folder; `false`
/// without such an add-on.
const WRITE_EXPRESSION: &str = r#"(() => {
  const policy = WebExtensionPolicy.getActiveExtensions().find(active => active.temporarilyInstalled);
  if (!policy?.extension?.localeData) return false;
  const locales = __LOCALES__;
  const rewrite = (target, tables) => {
    const data = target.localeData;
    const built = new Set([data.BUILTIN]);
    for (const [folder, messages] of Object.entries(tables)) {
      const code = folder.replace(/_/g, "-");
      data.locales?.set(code, folder);
      data.addLocale(code, messages, target);
      built.add(code);
    }
    for (const code of [...data.messages.keys()]) {
      if (!built.has(code)) data.messages.delete(code);
    }
  };
  const inContentProcess = (apply, tables, id) => {
    const shared = Cu.getGlobalForObject(Services);
    const { ExtensionProcessScript } = ChromeUtils.importESModule("resource://gre/modules/ExtensionProcessScript.sys.mjs");
    if (shared.WebExtensionPolicy?.getByID(id)) apply(ExtensionProcessScript.getExtensionChild(id), tables);
  };
  const { extension } = policy;
  rewrite(extension, locales);
  // A content process started from now on reads the tables from here
  extension.setSharedData("locales", extension.localeData.serialize());
  Services.ppmm.sharedData.flush();
  const script = `(${inContentProcess})(${rewrite}, ${JSON.stringify(locales)}, ${JSON.stringify(policy.id)})`;
  Services.ppmm.loadProcessScript("data:," + encodeURIComponent(script), false);
  return true;
})()"#;

/// Has the temporary add-on answer with the messages of `refresh`.
pub(in crate::driver::rdp) async fn write(
    connection: &Connection,
    refresh: &PageRefresh,
) -> Result<()> {
    let locales = serde_json::to_string(refresh.locales())?;
    let expression = WRITE_EXPRESSION.replace("__LOCALES__", &locales);
    let written = value_in_parent(connection, &expression).await?;
    let is_found = written == Value::Bool(true);
    if !is_found {
        return Err(Error::Protocol(
            "the add-on's messages were not found".to_owned(),
        ));
    }
    Ok(())
}
