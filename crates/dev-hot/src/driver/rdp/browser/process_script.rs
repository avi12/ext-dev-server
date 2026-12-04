//! Code of the dev server's run in new documents before any of their scripts: a hook the parent
//! process's privileged console loads into every content process, now and in those started later,
//! which runs the code through the `Debugger` API, past the document's CSP.

use serde::Serialize;
use serde_json::{json, Value};

use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::wire::replies::ConsoleActor;
use crate::driver::rdp::wire::replies::{Process, ProcessTarget};
use crate::driver::rdp::{evaluate, evaluate_json, ROOT_ACTOR};
use crate::error::Result;

/// The parent process, whose console runs with the browser's own privileges.
const PARENT_PROCESS_ID: u64 = 0;
/// Where Firefox keeps the module that hands a privileged scope the `Debugger` API, newest first.
const DEBUGGER_MODULES: [&str; 2] = [
    "moz-src:///devtools/platform/jsdebugger.sys.mjs",
    "resource://gre/modules/jsdebugger.sys.mjs",
];

/// Runs in each content process. On each new top-level document that one of `matches` matches, or,
/// without `matches`, that belongs to a temporarily installed add-on, it runs `code` in the
/// document's own world. A newer hook of the same `name` replaces the one loaded before it.
const PROCESS_SCRIPT: &str = r#"(() => {
  const { name, code, matches, moment, modules, url } = __CONFIG__;
  const KEY = Symbol.for("ext-dev-server." + name);
  const shared = Cu.getGlobalForObject(Services);
  if (shared[KEY]) Services.obs.removeObserver(shared[KEY], moment);
  delete shared[KEY];
  for (const module of modules) {
    if (typeof Debugger === "function") break;
    try {
      ChromeUtils.importESModule(module).addDebuggerToGlobal(globalThis);
    } catch {}
  }
  if (typeof Debugger !== "function" || matches?.length === 0) return;
  const debuggee = new Debugger();
  const pages = matches && new MatchPatternSet(matches);
  const isTarget = window => pages
    ? pages.matches(window.document.documentURI)
    : window.document.nodePrincipal.addonPolicy?.temporarilyInstalled;
  const observer = {
    observe(subject) {
      try {
        const window = subject.defaultView ?? subject;
        if (window.top !== window || !isTarget(window)) return;
        const global = debuggee.addDebuggee(window);
        try {
          global.executeInGlobal(code, { url });
        } finally {
          debuggee.removeDebuggee(window);
        }
      } catch (error) {
        Cu.reportError(error);
      }
    }
  };
  shared[KEY] = observer;
  Services.obs.addObserver(observer, moment);
})()"#;

/// Loads `__SCRIPT__` into every content process, replacing the copy an earlier call loaded.
const LOAD_EXPRESSION: &str = r#"(() => {
  const PREFIX = "data:,/*ext-dev-server-__NAME__*/";
  for (const [url] of Services.ppmm.getDelayedProcessScripts()) {
    if (url.startsWith(PREFIX)) Services.ppmm.removeDelayedProcessScript(url);
  }
  Services.ppmm.loadProcessScript(PREFIX + encodeURIComponent(__SCRIPT__), true);
  return true;
})()"#;

/// When a hook runs its code, each before the document's first script.
#[derive(Debug, Clone, Copy, Serialize)]
pub(in crate::driver::rdp) enum Moment {
    /// As the document's global is made, before the extension's APIs are on it.
    #[serde(rename = "content-document-global-created")]
    GlobalCreated,
    /// Once the document has its root element, with the extension's APIs in place.
    #[serde(rename = "document-element-inserted")]
    RootInserted,
}

/// One hook.
#[derive(Debug, Serialize)]
pub(in crate::driver::rdp) struct Hook<'hook> {
    /// Tells it apart from the other hooks.
    pub(in crate::driver::rdp) name: &'static str,
    /// What it runs in a new document.
    pub(in crate::driver::rdp) code: &'hook str,
    /// When it runs it.
    pub(in crate::driver::rdp) moment: Moment,
    /// The match patterns of the documents; the temporary add-on's own without any.
    pub(in crate::driver::rdp) matches: Option<&'hook [String]>,
    /// The script URL the code is known by in stacks.
    pub(in crate::driver::rdp) url: &'static str,
}

#[derive(Serialize)]
struct HookConfig<'hook> {
    #[serde(flatten)]
    hook: Hook<'hook>,
    modules: [&'static str; 2],
}

/// The console of the browser's parent process.
pub(in crate::driver::rdp) async fn parent_console(
    connection: &Connection,
) -> Result<ConsoleActor> {
    let process: Process = connection
        .query(json!({ "to": ROOT_ACTOR, "type": "getProcess", "id": PARENT_PROCESS_ID }))
        .await?;
    let descriptor = process.process_descriptor.actor;
    let target: ProcessTarget = connection
        .query(json!({ "to": descriptor, "type": "getTarget" }))
        .await?;
    Ok(target.process.console_actor)
}

/// What `expression` resolves to in the parent process.
pub(in crate::driver::rdp) async fn value_in_parent(
    connection: &Connection,
    expression: &str,
) -> Result<Value> {
    let console = parent_console(connection).await?;
    evaluate_json(connection, &console, expression).await
}

/// Has every content process run `script`, now and in those started later, in place of the one
/// loaded under `name` before it.
pub(in crate::driver::rdp) async fn load_script(
    connection: &Connection,
    name: &str,
    script: &str,
) -> Result<()> {
    let expression = LOAD_EXPRESSION
        .replace("__NAME__", name)
        .replace("__SCRIPT__", &serde_json::to_string(script)?);
    let console = parent_console(connection).await?;
    let loaded = evaluate(connection, &console, &expression).await?;
    loaded.checked().map(drop)
}

/// Has every content process run `hook` from now on.
pub(in crate::driver::rdp) async fn load(connection: &Connection, hook: Hook<'_>) -> Result<()> {
    let name = hook.name;
    let config = serde_json::to_string(&HookConfig {
        hook,
        modules: DEBUGGER_MODULES,
    })?;
    let script = PROCESS_SCRIPT.replace("__CONFIG__", &config);
    load_script(connection, name, &script).await
}
