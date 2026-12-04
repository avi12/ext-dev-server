//! The hook every content process runs: each context the temporary add-on's content scripts get
//! keeps a ledger from before its first script, and is marked with the scripts that build has, so a
//! later swap knows which copies are old.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::driver::ledger::{self, LEDGER_URL};
use crate::driver::rdp::browser::process_script;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;
use crate::extension::content_scripts::World;
use crate::extension::refresh::PageRefresh;

const HOOK_NAME: &str = "isolated-hook";
/// What a content process keeps the on-request executions under.
pub(in crate::driver::rdp) const EXECUTED_KEY: &str = "ext-dev-server.executed";
/// The global of a content script's sandbox that holds the scripts it was given.
pub(super) const MARKS_KEY: &str = "ext-dev-server.isolated-marks";

/// The text of each isolated script, by file.
pub(super) type Marks<'refresh> = BTreeMap<&'refresh str, String>;

/// Runs in each content process. `ExtensionContent.getContext` makes every content script context,
/// those of a reinstall in the documents already open too.
const SCRIPT: &str = r#"(() => {
  const { ledger, mark, ledgerUrl } = __CONFIG__;
  const { ExtensionContent } = ChromeUtils.importESModule("resource://gre/modules/ExtensionContent.sys.mjs");
  const ORIGINAL = Symbol.for("ext-dev-server.getContext");
  const prepared = (ExtensionContent[Symbol.for("ext-dev-server.prepared")] ??= new WeakSet());
  const original = (ExtensionContent[ORIGINAL] ??= ExtensionContent.getContext);
  ExtensionContent.getContext = (extension, window) => {
    const context = original.call(ExtensionContent, extension, window);
    const isOwn = extension.policy?.id === __OWN_ADDON__ && !context.isExtensionPage;
    if (isOwn && !prepared.has(context)) {
      prepared.add(context);
      try {
        Cu.evalInSandbox(ledger, context.sandbox, "latest", ledgerUrl, 1);
        Cu.evalInSandbox(mark, context.sandbox);
      } catch (error) {
        Cu.reportError(error);
      }
    }
    return context;
  };
  // What the add-on runs or inserts on request, kept so a rebuilt file can be run there again
  const EXECUTE = Symbol.for("ext-dev-server.handleActorExecute");
  const shared = Cu.getGlobalForObject(Services);
  const executed = (shared[Symbol.for("__EXECUTED__")] ??= new Map());
  const execute = (ExtensionContent[EXECUTE] ??= ExtensionContent.handleActorExecute);
  ExtensionContent.handleActorExecute = (request, ...rest) => {
    const { cssPaths = [], removeCSS } = request.options;
    const key = JSON.stringify([request.windows, request.options.jsExecuteScriptSources, cssPaths]);
    if (removeCSS) {
      // A stylesheet the dev server inserted again stands under a newer address
      const standing = executed.get(key)?.standing;
      if (standing) request = { ...request, options: { ...request.options, cssPaths: standing } };
      executed.delete(key);
    } else {
      executed.set(key, { request });
    }
    return execute.call(ExtensionContent, request, ...rest);
  };
})()"#;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HookConfig {
    ledger: String,
    mark: String,
    ledger_url: &'static str,
}

/// The scripts `refresh` has for the add-on's isolated worlds.
pub(super) fn marks_of(refresh: &PageRefresh) -> Marks<'_> {
    refresh
        .isolated_scripts
        .iter()
        .map(|script| (script.file.as_str(), format!("{:x}", script.text_hash())))
        .collect()
}

/// Marks a sandbox as given `marks`, those of other files kept.
pub(super) fn mark_expression(marks: &Marks<'_>) -> Result<String> {
    let key = serde_json::to_string(MARKS_KEY)?;
    let marks = serde_json::to_string(marks)?;
    Ok(format!(
        "globalThis[Symbol.for({key})] = {{ ...globalThis[Symbol.for({key})], ...{marks} }};"
    ))
}

/// Has every content process give the contexts it makes from now on the ledger and the marks of
/// `refresh`.
pub(super) async fn load(connection: &Connection, refresh: &PageRefresh) -> Result<()> {
    let config = serde_json::to_string(&HookConfig {
        ledger: ledger::install(None, World::Isolated, &refresh.swap.restored_globals)?,
        mark: mark_expression(&marks_of(refresh))?,
        ledger_url: LEDGER_URL,
    })?;
    let script = SCRIPT
        .replace("__EXECUTED__", EXECUTED_KEY)
        .replace("__CONFIG__", &config);
    process_script::load_script(connection, HOOK_NAME, &script).await
}
