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
use crate::extension::refresh::{restore_expression, stand_in_expression, PageRefresh, Ruleset};
use crate::orchestrator::Build;

/// Leaves the dev server's own file out of what the build changed. A build that doesn't empty its
/// output keeps the file, so the next one would otherwise reload the extension for it.
pub(super) fn forget_own_files(build: &mut Build) {
    let is_built = |file: &String| file != PAGE_MESSAGES_FILE;
    build.changed_files.retain(is_built);
    build.removed_files.retain(is_built);
}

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
    /// The static rulesets it applies.
    rulesets: Vec<Ruleset>,
    /// The ids of the static rulesets session rules stand in for.
    replaced: BTreeSet<String>,
}

impl Overlay {
    /// Nothing stands in yet for what `loaded` built.
    pub(super) fn new(loaded: &PageRefresh) -> Self {
        Self {
            messages: Arc::clone(&loaded.messages),
            is_overriding_messages: false,
            rulesets: loaded.rulesets.clone(),
            replaced: BTreeSet::new(),
        }
    }

    /// Has the build's scripts and pages answer with its messages, once they differ from the
    /// loaded ones, by the browser's own tables (`is_writable`) or a stand-in. When this build
    /// changed them, its extension scripts count as changed and how an open context is brought up
    /// to date is returned.
    pub(super) fn messages(&mut self, build: &mut Build, is_writable: bool) -> Option<Messages> {
        forget_own_files(build);
        let is_applied = is_writable || build.refresh.swap.in_place.should_apply_locales;
        if !is_applied {
            return None;
        }
        let is_changed = self.messages != build.refresh.messages;
        self.is_overriding_messages |= is_changed;
        let previous = std::mem::replace(&mut self.messages, Arc::clone(&build.refresh.messages));
        if is_writable {
            return is_changed.then(|| {
                rerun_for_messages(build);
                Messages::Written
            });
        }
        if !self.is_overriding_messages {
            return None;
        }
        let expression = match build.refresh.message_override_expression(&previous) {
            Ok(expression) => expression,
            Err(error) => {
                tracing::warn!("the rebuilt messages were not applied: {error}");
                return None;
            }
        };
        build
            .refresh
            .prepend_to_extension_scripts(&format!("{expression};"));
        build.refresh.set_message_override(&expression);
        if let Err(error) = write_page_messages(&build.refresh, &expression) {
            tracing::warn!("pages opened from now on show the loaded messages: {error}");
        }
        is_changed.then(|| {
            rerun_for_messages(build);
            Messages::StandIn(expression)
        })
    }

    /// Brings the running background up to date: its messages with `messages`, and the rules of
    /// the static rulesets this build changed.
    pub(super) async fn apply<D: BrowserDriver>(
        &mut self,
        driver: &D,
        refresh: &PageRefresh,
        messages: Option<&Messages>,
        has_native_rulesets: bool,
    ) {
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
        if !has_native_rulesets {
            self.apply_rulesets(driver, refresh).await;
        }
    }

    async fn apply_rulesets<D: BrowserDriver>(&mut self, driver: &D, refresh: &PageRefresh) {
        let changed: Vec<&Ruleset> = refresh
            .rulesets
            .iter()
            .filter(|ruleset| !self.rulesets.contains(ruleset))
            .collect();
        if changed.is_empty() {
            return;
        }
        // One call sets every stand-in, so those of unchanged rulesets are set again
        let standing: Vec<&Ruleset> = refresh
            .rulesets
            .iter()
            .filter(|ruleset| changed.contains(ruleset) || self.replaced.contains(&ruleset.id))
            .collect();
        let replaced = match stand_in_expression(&standing, &self.replaced) {
            Ok(expression) => ran::<BTreeSet<String>, D>(driver, &expression).await,
            Err(error) => Err(error.to_string()),
        };
        let replaced = match replaced {
            Ok(replaced) => replaced,
            Err(error) => {
                tracing::warn!(
                    "The rebuilt rulesets wait for the extension's next reload: {error}"
                );
                return;
            }
        };
        for ruleset in changed.iter().filter(|set| !replaced.contains(&set.id)) {
            tracing::info!(
                "The ruleset {} is disabled - its new rules wait for a reload",
                ruleset.id
            );
        }
        for id in &replaced {
            tracing::info!("Session rules stand in for the ruleset {id}");
        }
        self.replaced = replaced;
        self.rulesets.clone_from(&refresh.rulesets);
    }

    /// Undoes the stand-ins ahead of a reload into `refresh`, which reads the build natively.
    pub(super) async fn retire<D: BrowserDriver>(&mut self, driver: &D, refresh: &PageRefresh) {
        if !self.replaced.is_empty() {
            let restored = match restore_expression(&self.replaced) {
                Ok(expression) => ran::<IgnoredAny, D>(driver, &expression).await.map(drop),
                Err(error) => Err(error.to_string()),
            };
            if let Err(error) = restored {
                tracing::warn!("the static rulesets may stay disabled: {error}");
            }
        }
        if refresh.swap.in_place.should_apply_locales {
            if let Err(error) = clear_page_messages(refresh) {
                tracing::warn!("pages may show messages of an earlier build: {error}");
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
