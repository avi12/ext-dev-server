//! Scripts that run where the extension asks, not where a manifest entry says: user scripts
//! (`chrome.userScripts`) and the files it runs on request (`scripting.executeScript`, a
//! `<script>` it adds). An open document runs the new copy in the very worlds its debugger says
//! ran the old one. A file run on request is read anew the next time; the browser keeps each
//! registered user script file as it read it, so a rebuilt one is also registered again,
//! unchanged, from the background.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::driver::cdp::protocol::{Method, NoParams, ScriptSource, ScriptSourceParams};
use crate::driver::cdp::session::tracking::isolated_ledger;
use crate::driver::cdp::session::Session;
use crate::driver::cdp::CdpClient;
use crate::driver::{ledger, BrowserDriver, PAGE_REFRESH_TIMEOUT};
use crate::error::Result;
use crate::extension::content_scripts::World;
use crate::extension::refresh::{is_same_source, PageRefresh, Script, BUILD_QUERY};
use futures_util::future::join_all;
use tokio::time::timeout;

/// The files of every registered user script; none where the user hasn't allowed user scripts.
const REGISTERED_FILES: &str = r"(async () => {
  try {
    const scripts = await chrome.userScripts.getScripts();
    return scripts.flatMap(script => script.js ?? []).flatMap(source => source.file ?? []);
  } catch {
    return [];
  }
})()";

/// Called with the rebuilt files: registers again every user script that names one, which has the
/// browser read its files anew.
const REGISTER_AGAIN: &str = r"(async files => {
  const bare = file => file.replace(/^\//, '');
  const scripts = (await chrome.userScripts.getScripts())
    .filter(script => script.js?.some(source => source.file && files.includes(bare(source.file))));
  if (scripts.length) await chrome.userScripts.update(scripts);
  return scripts.length;
})";

/// One file's copies in one context.
struct Copies<'script> {
    script: &'script Script,
    /// The debugger's ids of the copies the context ran, the latest last.
    ids: Vec<String>,
}

/// The copies one context of a document ran, in the order it first ran them.
type Ran<'script> = BTreeMap<u64, Vec<Copies<'script>>>;

/// What the scripts of one build are swapped with.
#[derive(Clone, Copy)]
struct UserSwap<'build> {
    refresh: &'build PageRefresh,
    origin: &'build str,
    /// Every registered and changed file, as the build has it.
    scripts: &'build [Script],
    changed: &'build [String],
}

/// The file of `scripts` that the script at `url` is a copy of: the browser's own, or one the dev
/// server evaluated.
fn copy_of<'script>(
    scripts: &'script [Script],
    origin: &str,
    url: &str,
) -> Option<&'script Script> {
    scripts.iter().find(|script| {
        url.strip_prefix(origin) == Some(script.file.as_str())
            || url
                .strip_prefix(script.file.as_str())
                .and_then(|rest| rest.strip_prefix('?'))
                .is_some_and(|query| query.starts_with(BUILD_QUERY))
    })
}

impl Session {
    /// The copies each of the target's contexts ran. A module is left to its importer: its text
    /// is no script of its own.
    async fn ran_copies<'build>(&mut self, swap: UserSwap<'build>) -> Result<Ran<'build>> {
        self.call(Method::RuntimeEnable, &NoParams {}).await?;
        self.call(Method::DebuggerEnable, &NoParams {}).await?;
        let mut ran = Ran::new();
        for parsed in self.scripts.iter().filter(|parsed| !parsed.is_module) {
            let Some(script) = copy_of(swap.scripts, swap.origin, &parsed.url) else {
                continue;
            };
            let copies = ran.entry(parsed.execution_context_id).or_default();
            let id = parsed.script_id.clone();
            match copies
                .iter_mut()
                .find(|known| known.script.file == script.file)
            {
                Some(known) => known.ids.push(id),
                None => copies.push(Copies {
                    script,
                    ids: vec![id],
                }),
            }
        }
        Ok(ran)
    }

    /// Whether the script `script_id` already holds `script`'s text, as a document that loaded
    /// after the registration does.
    async fn is_current(&mut self, script: &Script, script_id: &str) -> Result<bool> {
        let parameters = ScriptSourceParams { script_id };
        let reply = self
            .call(Method::DebuggerGetScriptSource, &parameters)
            .await?;
        let ScriptSource { script_source } = serde_json::from_value(reply)?;
        Ok(is_same_source(&script.source, &script_source))
    }

    /// Swaps the changed copies of one context; tells whether it was handed any.
    async fn swap_context(
        &mut self,
        context_id: u64,
        copies: &[Copies<'_>],
        swap: UserSwap<'_>,
    ) -> Result<bool> {
        let context = self
            .contexts
            .iter()
            .find(|context| context.id == context_id);
        let Some(is_page_world) = context.map(|context| context.aux_data.is_default) else {
            return Ok(false);
        };
        let mut stale = Vec::new();
        for Copies { script, ids } in copies {
            let is_changed = swap.changed.contains(&script.file);
            let Some(latest) = ids.last().filter(|_| is_changed) else {
                continue;
            };
            let is_current = self.is_current(script, latest).await?;
            if !is_current {
                stale.push(*script);
            }
        }
        if stale.is_empty() {
            return Ok(false);
        }
        let settings = &swap.refresh.swap;
        let is_ledger_kept = if is_page_world {
            if settings.is_ledger_kept() {
                let globals = &settings.restored_globals;
                let install = ledger::install(Some(swap.origin), World::Main, globals)?;
                self.value_in(&install, context_id).await?;
            }
            settings.is_ledger_kept()
        } else {
            let presence = self.value_in(ledger::PRESENCE, context_id).await?;
            presence == Some(Value::Bool(true))
        };
        let is_user_script_world = !is_page_world
            && stale
                .iter()
                .any(|script| swap.refresh.user_script_files.contains(&script.file));
        let is_scanned = is_user_script_world && !is_ledger_kept;
        if is_scanned {
            // A scan can't tell the copies apart, so all of them stop and all run again
            self.release_world(context_id, false).await?;
            stale = copies.iter().map(|copies| copies.script).collect();
        } else if !is_ledger_kept {
            // The listeners the old copies put on the window and document are told by their
            // script, which leaves those of whatever else runs in this world
            let old: Vec<&str> = copies
                .iter()
                .filter(|copies| stale.contains(&copies.script))
                .flat_map(|copies| copies.ids.iter().map(String::as_str))
                .collect();
            self.remove_dom_listeners(context_id, Some(&old)).await?;
        }
        if !is_page_world {
            let install = isolated_ledger(Some(swap.origin), swap.refresh)?;
            self.value_in(&install, context_id).await?;
        }
        for script in stale {
            if is_ledger_kept {
                let release = ledger::release(Some(&script.file), None)?;
                self.value_in(&release, context_id).await?;
            }
            if !is_page_world {
                self.value_in(&ledger::begin(&script.copy)?, context_id)
                    .await?;
            }
            self.value_in(&script.source, context_id).await?;
        }
        Ok(true)
    }

    async fn swap_ran(&mut self, swap: UserSwap<'_>) -> Result<bool> {
        let ran = self.ran_copies(swap).await?;
        let mut is_swapped = false;
        for (context_id, copies) in ran {
            is_swapped |= self.swap_context(context_id, &copies, swap).await?;
        }
        Ok(is_swapped)
    }
}

impl CdpClient {
    /// The files the extension's user scripts are registered with.
    pub(in crate::driver::cdp) async fn read_user_script_files(&self) -> Result<Vec<String>> {
        let Some(files) = self.evaluate_in_background(REGISTERED_FILES).await? else {
            return Ok(Vec::new());
        };
        let files: Vec<String> = serde_json::from_value(files)?;
        let bare = |file: String| file.trim_start_matches('/').to_owned();
        Ok(files.into_iter().map(bare).collect())
    }

    /// Registers the user scripts naming a `changed` file again and runs the new copies of every
    /// `changed` file in the open documents that ran the old ones; returns how many targets those
    /// were.
    pub(in crate::driver::cdp) async fn swap_ran_copies(
        &self,
        refresh: &PageRefresh,
        changed: &[String],
    ) -> Result<usize> {
        let Some(origin) = &self.origin else {
            return Ok(0);
        };
        let is_registered = changed
            .iter()
            .any(|file| refresh.user_script_files.contains(file));
        if is_registered {
            let register = format!("{REGISTER_AGAIN}({})", serde_json::to_string(changed)?);
            self.evaluate_in_background(&register).await?;
        }
        let scripts = refresh.scripts_run_by_file(changed)?;
        let swap = UserSwap {
            refresh,
            origin,
            scripts: &scripts,
            changed,
        };
        let targets = self.list_targets().await?.into_iter().filter(|target| {
            target.kind.is_frame_host() && !target.url.starts_with(origin.as_str())
        });
        let swaps = targets.map(|target| async move {
            let url = target.debugger_url()?;
            let swapping = async {
                let mut session = Session::open(url).await?;
                let outcome = session.swap_ran(swap).await;
                session.close().await;
                outcome
            };
            match timeout(PAGE_REFRESH_TIMEOUT, swapping).await {
                Ok(Ok(is_swapped)) => is_swapped.then_some(()),
                Ok(Err(error)) => {
                    tracing::debug!("{} kept the scripts it ran: {error}", target.id);
                    None
                }
                Err(_elapsed) => None,
            }
        });
        Ok(join_all(swaps).await.into_iter().flatten().count())
    }
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::session::user_scripts::*;

    #[test]
    fn a_copy_is_told_by_the_browsers_url_or_the_dev_servers() {
        let scripts = [Script {
            file: "us.js".to_owned(),
            source: "".into(),
            copy: String::new(),
        }];
        let origin = "chrome-extension://a/";
        let file_of = |url| copy_of(&scripts, origin, url).map(|script| script.file.as_str());
        assert_eq!(file_of("chrome-extension://a/us.js"), Some("us.js"));
        assert_eq!(file_of("us.js?ext-dev-build=1f"), Some("us.js"));
        assert_eq!(file_of("chrome-extension://b/us.js"), None);
        assert_eq!(file_of("us.js"), None);
    }
}
