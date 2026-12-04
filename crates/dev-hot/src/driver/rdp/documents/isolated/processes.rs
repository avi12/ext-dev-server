//! The add-on's content script sandboxes, reached through the console of each content process:
//! which frames have one, and the steps run in them.

use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::driver::rdp::documents::isolated::hook::MARKS_KEY;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::wire::replies::{ConsoleActor, ProcessTarget, Processes};
use crate::driver::rdp::{evaluate, ROOT_ACTOR};
use crate::error::{Error, Result};

/// What the process keeps the listed sandboxes under, for the steps that follow.
const LISTED_KEY: &str = "ext-dev-server.sandboxes";

/// Answers the temporary add-on's content script frames in this process, as JSON.
const LIST_EXPRESSION: &str = r#"(() => {
  const shared = Cu.getGlobalForObject(Services);
  const policy = shared.WebExtensionPolicy?.getActiveExtensions().find(active => active.id === __OWN_ADDON__);
  if (!policy) return "[]";
  const { ExtensionContent } = ChromeUtils.importESModule("resource://gre/modules/ExtensionContent.sys.mjs");
  const describe = `(() => {
    if (globalThis.chrome?.runtime?.id !== __ID__ || location.protocol === "moz-extension:") return null;
    let parentUrl = null;
    try {
      if (parent !== window) parentUrl = parent.location.href;
    } catch {}
    const marks = globalThis[Symbol.for("__MARKS__")] ?? {};
    return JSON.stringify({ url: location.href, parentUrl, isTop: top === window, marks });
  })()`.replace("__ID__", JSON.stringify(policy.id));
  const sandboxes = [];
  const frames = [];
  for (const sandbox of ExtensionContent.getAllContentScriptGlobals()) {
    try {
      const frame = Cu.evalInSandbox(describe, sandbox);
      if (!frame) continue;
      frames.push({ ...JSON.parse(frame), index: sandboxes.length });
      sandboxes.push(sandbox);
    } catch {}
  }
  shared[Symbol.for("__LISTED__")] = sandboxes;
  return JSON.stringify(frames);
})()"#;

/// Runs each job's steps in its listed sandbox, each step on its own so one that throws leaves the
/// next to run; answers what was thrown. A script whose top-level `let`, `const` or `class` an
/// earlier copy declared, which throws before running anything, runs in a function of its own.
const RUN_EXPRESSION: &str = r#"(() => {
  const { sources, jobs } = __RUN__;
  const sandboxes = Cu.getGlobalForObject(Services)[Symbol.for("__LISTED__")] ?? [];
  const thrown = [];
  const run = (code, sandbox, name) => {
    try {
      Cu.evalInSandbox(code, sandbox, "latest", name, 1);
    } catch (error) {
      if (!String(error).startsWith("SyntaxError: redeclaration of ")) throw error;
      Cu.evalInSandbox("(function () {" + code + "\n}).call(globalThis);", sandbox, "latest", name, 1);
    }
  };
  for (const { index, steps } of jobs) {
    for (const step of steps) {
      const { name, code } = sources[step];
      try {
        run(code, sandboxes[index], name);
      } catch (error) {
        thrown.push(name + ": " + error);
      }
    }
  }
  return JSON.stringify(thrown);
})()"#;

/// One frame's content script sandbox.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Frame {
    /// Where the process holds it.
    pub(super) index: usize,
    pub(super) url: String,
    pub(super) parent_url: Option<String>,
    pub(super) is_top: bool,
    /// The scripts it was given, by file.
    pub(super) marks: std::collections::BTreeMap<String, String>,
}

/// One content process and its add-on frames.
pub(super) struct ContentProcess {
    console: ConsoleActor,
    pub(super) frames: Vec<Frame>,
}

/// Code run in a sandbox, known in stacks by `name`.
#[derive(Debug, Serialize)]
pub(super) struct Source {
    pub(super) name: String,
    pub(super) code: String,
}

/// The sources one sandbox runs, in order.
#[derive(Debug, Serialize)]
pub(super) struct Job {
    pub(super) index: usize,
    pub(super) steps: Vec<usize>,
}

#[derive(Serialize)]
struct Run<'run> {
    sources: &'run [Source],
    jobs: &'run [Job],
}

/// The JSON text `expression` answers in `console`. A process console awaits nothing.
async fn answered<T: serde::de::DeserializeOwned>(
    connection: &Connection,
    console: &ConsoleActor,
    expression: &str,
) -> Result<T> {
    let reply = evaluate(connection, console, expression).await?.checked()?;
    let text = reply
        .text()
        .ok_or_else(|| Error::Protocol("a content process answered no JSON".to_owned()))?;
    Ok(serde_json::from_str(text)?)
}

/// The content processes holding a content script of the add-on. One that is gone or doesn't
/// answer is left out.
pub(super) async fn list(connection: &Connection) -> Result<Vec<ContentProcess>> {
    let Processes { processes } = connection
        .query(json!({ "to": ROOT_ACTOR, "type": "listProcesses" }))
        .await?;
    let expression = LIST_EXPRESSION
        .replace("__MARKS__", MARKS_KEY)
        .replace("__LISTED__", LISTED_KEY);
    let listing = processes
        .iter()
        .filter(|process| !process.is_parent)
        .map(|process| {
            let expression = &expression;
            async move {
                let target: ProcessTarget = connection
                    .query(json!({ "to": process.actor, "type": "getTarget" }))
                    .await?;
                let console = target.process.console_actor;
                let frames = answered(connection, &console, expression).await?;
                Ok::<_, Error>(ContentProcess { console, frames })
            }
        });
    let mut found = Vec::new();
    for outcome in join_all(listing).await {
        match outcome {
            Ok(process) if process.frames.is_empty() => {}
            Ok(process) => found.push(process),
            Err(error) => tracing::debug!("a content process was not asked: {error}"),
        }
    }
    Ok(found)
}

impl ContentProcess {
    /// Runs `jobs` in the sandboxes listed.
    pub(super) async fn run(
        &self,
        connection: &Connection,
        sources: &[Source],
        jobs: &[Job],
    ) -> Result<()> {
        if jobs.is_empty() {
            return Ok(());
        }
        let run = serde_json::to_string(&Run { sources, jobs })?;
        let expression = RUN_EXPRESSION
            .replace("__LISTED__", LISTED_KEY)
            .replace("__RUN__", &run);
        let thrown: Vec<String> = answered(connection, &self.console, &expression).await?;
        for error in thrown {
            tracing::warn!("a content script threw - {error}");
        }
        Ok(())
    }
}
