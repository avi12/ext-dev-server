//! What the browser reads only as it loads the extension, applied to the running one as the
//! project has it (`SwapSettings`): rebuilt messages are written into the browser's own tables
//! where it can, else they stand in for `chrome.i18n.getMessage` and what the browser localized,
//! and rebuilt static rulesets stand in as session rules. A reload takes both in natively, so they
//! are undone before one.

mod pages;

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::Value;

use self::pages::{clear_page_messages, write_page_messages, PAGE_MESSAGES_FILE};
use crate::driver::BrowserDriver;
use crate::extension::refresh::{
    hook_expression, restore_expression, stand_in_expression, PageRefresh, Ruleset,
};
use crate::orchestrator::Build;

/// Leaves the dev server's own file out of what the build changed. A build that doesn't empty its
/// output keeps the file, so the next one would otherwise reload the extension for it.
pub(super) fn forget_own_files(build: &mut Build) {
    let is_built = |file: &String| file != PAGE_MESSAGES_FILE;
    build.changed_files.retain(is_built);
    build.removed_files.retain(is_built);
}

/// A toolbar popup is attached to only after its scripts ran, and with no script of the dev
/// server's in its folder it has run the loaded build: loaded again, it runs the prelude first.
const RELOAD_LATE_POPUP: &str = "if (document.readyState === \"complete\" && globalThis.chrome?.extension?.getViews?.({ type: \"popup\" }).includes(window)) location.reload()";

/// How rebuilt messages reach the running extension.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Messages {
    /// The browser's own tables are rewritten.
    Written,
    /// An expression stands in for `getMessage` in each open context.
    StandIn(String),
}

impl Messages {
    /// What an open page runs before it is brought up to date.
    pub(super) fn page_expression(&self) -> &str {
        match self {
            Self::Written => "",
            Self::StandIn(expression) => expression,
        }
    }
}

/// What the running extension has in place of what it loaded.
pub(super) struct Overlay {
    /// The messages it answers with, by locale.
    messages: Arc<Value>,
    /// Whether they are no longer the ones it was loaded with.
    is_overriding_messages: bool,
    /// The static rulesets of the build before, or as loaded.
    rulesets: Vec<Ruleset>,
    /// The ids of the rulesets rebuilt since the load, which stand-ins take over from.
    rebuilt: BTreeSet<String>,
    /// What extension pages run ahead of their own scripts, once anything stands in.
    page_prelude: Option<String>,
}

impl Overlay {
    /// Nothing stands in yet for what `loaded` built.
    pub(super) fn new(loaded: &PageRefresh) -> Self {
        Self {
            messages: Arc::clone(&loaded.messages),
            is_overriding_messages: false,
            rulesets: loaded.rulesets.clone(),
            rebuilt: BTreeSet::new(),
            page_prelude: None,
        }
    }

    /// What extension pages are to run ahead of their own scripts.
    pub(super) fn page_prelude(&self) -> Option<&str> {
        self.page_prelude.as_deref()
    }

    /// Has the build's scripts and pages answer with its messages, once they differ from the
    /// loaded ones, by the browser's own tables (`is_writable`) or a stand-in. When this build
    /// changed them, its extension scripts count as changed and how an open context is brought up
    /// to date is returned.
    pub(super) fn messages(&mut self, build: &mut Build, is_writable: bool) -> Option<Messages> {
        forget_own_files(build);
        let is_applied = is_writable || build.refresh.swap.in_place.should_apply_locales;
        let is_changed = is_applied && self.messages != build.refresh.messages;
        self.is_overriding_messages |= is_changed;
        let previous = std::mem::replace(&mut self.messages, Arc::clone(&build.refresh.messages));
        if is_writable {
            return is_changed.then(|| {
                rerun_for_messages(build);
                Messages::Written
            });
        }
        let expression = self
            .is_overriding_messages
            .then(|| build.refresh.message_override_expression(&previous))
            .and_then(|expression| {
                expression
                    .map_err(|error| {
                        tracing::warn!("the rebuilt messages were not applied: {error}");
                    })
                    .ok()
            });
        if let Some(expression) = &expression {
            build
                .refresh
                .prepend_to_extension_scripts(&format!("{expression};"));
            build.refresh.set_message_override(expression);
        }
        self.keep_page_prelude(&mut build.refresh, expression.as_deref());
        let expression = expression.filter(|_| is_changed)?;
        rerun_for_messages(build);
        Some(Messages::StandIn(expression))
    }

    /// Notes the rulesets this build rebuilt, hooks the background's later starts for them, and
    /// keeps what extension pages run first: that hook and the `messages` override.
    fn keep_page_prelude(&mut self, refresh: &mut PageRefresh, messages: Option<&str>) {
        let rebuilt = refresh
            .rulesets
            .iter()
            .filter(|ruleset| !self.rulesets.contains(ruleset))
            .map(|ruleset| ruleset.id.clone());
        self.rebuilt.extend(rebuilt);
        let standing = self.standing(refresh);
        let hook = (!standing.is_empty())
            .then(|| hook_expression(&standing))
            .and_then(|hook| {
                hook.map_err(|error| tracing::warn!("the rulesets keep their old rules: {error}"))
                    .ok()
            });
        if let Some(hook) = &hook {
            refresh.prepend_to_background(&format!("{hook};"));
        }
        let parts: Vec<&str> = messages.into_iter().chain(hook.as_deref()).collect();
        if parts.is_empty() {
            return;
        }
        let prelude = parts.join(";");
        if refresh.swap.in_place.is_build_read_only {
            self.page_prelude = Some(format!("{prelude};{RELOAD_LATE_POPUP}"));
            return;
        }
        if let Err(error) = write_page_messages(refresh, &prelude) {
            tracing::warn!("popups opened from now on may run the loaded build: {error}");
        }
        self.page_prelude = Some(prelude);
    }

    fn standing<'refresh>(&self, refresh: &'refresh PageRefresh) -> Vec<&'refresh Ruleset> {
        refresh
            .rulesets
            .iter()
            .filter(|ruleset| self.rebuilt.contains(&ruleset.id))
            .collect()
    }

    /// Brings the running background up to date: its messages with `messages`, and the rules of
    /// the static rulesets this build changed. False when the browser refused the rules, which a
    /// reload is then needed for.
    pub(super) async fn apply<D: BrowserDriver>(
        &mut self,
        driver: &D,
        refresh: &PageRefresh,
        messages: Option<&Messages>,
        has_native_rulesets: bool,
    ) -> bool {
        let outcome = match messages {
            Some(Messages::Written) => driver.write_messages(refresh).await,
            Some(Messages::StandIn(expression)) => {
                driver.evaluate_in_background(expression).await.map(drop)
            }
            None => Ok(()),
        };
        if let Err(error) = outcome {
            tracing::warn!("the extension keeps the loaded messages: {error}");
        }
        if let Some(prelude) = self.page_prelude() {
            driver.set_page_prelude(prelude);
        }
        has_native_rulesets || self.apply_rulesets(driver, refresh).await
    }

    async fn apply_rulesets<D: BrowserDriver>(
        &mut self,
        driver: &D,
        refresh: &PageRefresh,
    ) -> bool {
        let changed: Vec<&str> = refresh
            .rulesets
            .iter()
            .filter(|ruleset| !self.rulesets.contains(ruleset))
            .map(|ruleset| ruleset.id.as_str())
            .collect();
        if changed.is_empty() {
            return true;
        }
        let replaced = match stand_in_expression(&self.standing(refresh), &changed) {
            Ok(expression) => ran::<Vec<String>, D>(driver, &expression).await,
            Err(error) => Err(error.to_string()),
        };
        self.rulesets.clone_from(&refresh.rulesets);
        match replaced {
            Ok(replaced) => {
                for id in &changed {
                    if replaced.iter().any(|one| one == id) {
                        tracing::info!("Session rules stand in for the ruleset {id}");
                    } else {
                        tracing::info!("The ruleset {id} is off - its new rules apply once on");
                    }
                }
                true
            }
            Err(error) => {
                tracing::warn!("The rebuilt rulesets were refused: {error}");
                false
            }
        }
    }

    /// Undoes the stand-ins ahead of a reload into `refresh`, which reads the build natively.
    pub(super) async fn retire<D: BrowserDriver>(&mut self, driver: &D, refresh: &PageRefresh) {
        if !self.rebuilt.is_empty() {
            let restored = ran::<IgnoredAny, D>(driver, &restore_expression()).await;
            if let Err(error) = restored {
                tracing::warn!("the static rulesets may stay disabled: {error}");
            }
        }
        if self.page_prelude.is_some() {
            driver.set_page_prelude("");
            if let Err(error) = clear_page_messages(refresh) {
                tracing::warn!("pages may run what an earlier build prepared: {error}");
            }
        }
        *self = Self::new(refresh);
    }
}

/// Counts the extension's scripts as changed, so they are swapped and run again to read the
/// messages anew.
fn rerun_for_messages(build: &mut Build) {
    let refresh = &mut build.refresh;
    let scripts = refresh.isolated_scripts.iter().chain(&refresh.background);
    let files: Vec<String> = scripts
        .map(|script| script.file.clone())
        .chain(refresh.background_files.iter().cloned())
        .chain(refresh.localized_content_sheets().map(str::to_owned))
        .collect();
    let isolated = refresh.isolated_scripts.iter();
    refresh
        .rerun_files
        .extend(isolated.map(|script| script.file.clone()));
    for file in files {
        if !build.changed_files.contains(&file) {
            build.changed_files.push(file);
        }
    }
}

/// What `expression` answered in the background.
async fn ran<T: DeserializeOwned, D: BrowserDriver>(
    driver: &D,
    expression: &str,
) -> Result<T, String> {
    let value = driver
        .evaluate_in_background(expression)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("the background was out of reach")?;
    serde_json::from_value(value).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests;
