//! The files the add-on ran or inserted in documents on request (`scripting.executeScript`,
//! `scripting.insertCSS`), where no manifest entry says which documents those are. The content
//! processes' hook keeps each request as it is made, and the ones naming a rebuilt file are made
//! again, a stylesheet taken out and put back under a new address.

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::documents::isolated::EXECUTED_KEY;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;

/// How long the content processes get to say what they ran again.
const ANSWER_MILLISECONDS: u32 = 500;

/// Has every content process repeat the requests naming one of `__FILES__`. A content process
/// can't be answered by, so each tells the parent how many it repeated.
const REPEAT_EXPRESSION: &str = r#"(async files => {
  const inContentProcess = async (files, key) => {
    const executed = Cu.getGlobalForObject(Services)[Symbol.for(key)];
    const { ExtensionContent } = ChromeUtils.importESModule("resource://gre/modules/ExtensionContent.sys.mjs");
    // The browser's own, so what is repeated here is not recorded as the add-on's doing
    const execute = request => ExtensionContent[Symbol.for("ext-dev-server.handleActorExecute")]
      .call(ExtensionContent, request);
    const isNamed = url => files.some(file => url?.split("?")[0].endsWith("/" + file));
    // A new address for each rebuild: every cache on the way keeps a sheet by its address
    const version = Date.now();
    let repeated = 0;
    for (const [id, entry] of executed ?? []) {
      const { request } = entry;
      const { options } = request;
      const isSheet = options.cssPaths?.some(isNamed);
      if (!isSheet && !options.jsExecuteScriptSources?.some(source => isNamed(source.file))) continue;
      try {
        if (isSheet) {
          const standing = entry.standing ?? options.cssPaths;
          const next = options.cssPaths.map(path => path.split("?")[0] + "?ext-dev=" + version);
          await execute({ ...request, options: { ...options, cssPaths: standing, removeCSS: true } });
          await execute({ ...request, options: { ...options, cssPaths: next } });
          entry.standing = next;
        } else {
          await execute(request);
        }
        repeated++;
      } catch {
        // Its document is gone
        executed.delete(id);
      }
    }
    Services.cpmm.sendAsyncMessage("ext-dev-server:ran", { repeated });
  };
  let total = 0;
  const count = ({ data }) => { total += data.repeated; };
  Services.ppmm.addMessageListener("ext-dev-server:ran", count);
  const given = `${JSON.stringify(files)}, "__KEY__"`;
  Services.ppmm.loadProcessScript("data:," + encodeURIComponent(`(${inContentProcess})(${given})`), false);
  const { setTimeout } = ChromeUtils.importESModule("resource://gre/modules/Timer.sys.mjs");
  await new Promise(resolve => setTimeout(resolve, __WAIT__));
  Services.ppmm.removeMessageListener("ext-dev-server:ran", count);
  return total;
})(__FILES__)"#;

/// Brings the documents given one of `changed` on request up to the build; returns how many
/// requests were made again.
pub(in crate::driver::rdp) async fn repeat(
    connection: &Connection,
    changed: &[String],
) -> Result<usize> {
    let files = serde_json::to_string(changed)?;
    let expression = REPEAT_EXPRESSION
        .replace("__KEY__", EXECUTED_KEY)
        .replace("__WAIT__", &ANSWER_MILLISECONDS.to_string())
        .replace("__FILES__", &files);
    let repeated = value_in_parent(connection, &expression).await?;
    Ok(serde_json::from_value(repeated)?)
}
