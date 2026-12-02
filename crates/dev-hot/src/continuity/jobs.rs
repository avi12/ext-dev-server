//! Long-running work an extension does in the background (a download, an export, a sync) that a
//! swap of its background or a reload of its pages would cut off. The project names an expression
//! that tells whether such a job runs; while it does, every change that would end the job (the
//! background swap, an extension reload, a reload or close of the pages the jobs run in) is held
//! and applied the moment the jobs end. Everything else, such as content scripts and the pages the
//! user looks at, swaps at once.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::extension::pages::{PagePlan, PageUpdate};

/// Ends the probe early while a download the extension started through the downloads API is being
/// written: its `onChanged` listeners live in the background, so ending that would silence them.
const OWN_DOWNLOADS: &str = r#"const api = globalThis.browser ?? globalThis.chrome;
const downloads = await api?.downloads?.search({ state: "in_progress" }) ?? [];
if (downloads.some(item => !item.paused && item.byExtensionId === api.runtime.id)) return true;"#;

/// How often a held change asks whether the jobs ended.
pub const DEFAULT_IDLE_CHECK: Duration = Duration::from_secs(2);
/// How long a change is held at most before it is applied anyway, cutting the jobs off.
pub const DEFAULT_MAX_HOLD: Duration = Duration::from_mins(30);

/// The project's long-running jobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSettings {
    /// An expression evaluated in the extension's background (or, while it sleeps, one of its
    /// pages) that is truthy, or resolves truthy, while a job runs; a function is called first.
    /// No expression means the extension has no jobs to keep.
    pub busy_when: Option<String>,
    /// Extension pages the jobs run in (an offscreen document, a worker frame), never reloaded or
    /// closed while one runs.
    pub pages: BTreeSet<String>,
    /// How often a held change asks whether the jobs ended.
    pub idle_check: Duration,
    /// How long a change is held at most.
    pub max_hold: Duration,
}

impl Default for JobSettings {
    fn default() -> Self {
        Self {
            busy_when: None,
            pages: BTreeSet::new(),
            idle_check: DEFAULT_IDLE_CHECK,
            max_hold: DEFAULT_MAX_HOLD,
        }
    }
}

impl JobSettings {
    /// The expression the browser evaluates, resolving to `true` exactly while a job runs: one the
    /// `built_in` statements of the browser's driver find, the project's own, or, beside it, a
    /// download the extension started. None when there is nothing to ask.
    pub fn probe(&self, built_in: Option<&str>) -> Option<String> {
        let project = self.busy_when.as_ref().map(|busy_when| {
            format!(
                "{OWN_DOWNLOADS} const probe = ({busy_when}); \
                 return Boolean(await (typeof probe === \"function\" ? probe() : probe));"
            )
        });
        let is_nothing_to_ask = built_in.is_none() && project.is_none();
        if is_nothing_to_ask {
            return None;
        }
        let built_in = built_in.unwrap_or_default();
        let project = project.unwrap_or_else(|| "return false;".to_owned());
        Some(format!("(async () => {{ {{ {built_in} }} {project} }})()"))
    }

    /// Splits `plan` into what the open pages take now and what waits for the jobs to end: the
    /// updates of the pages the jobs run in, and of the `offscreen` documents, which hold what a
    /// running job records or plays.
    pub fn split(&self, plan: PagePlan, offscreen: &[String]) -> (PagePlan, Vec<PageUpdate>) {
        let (held, now): (Vec<PageUpdate>, Vec<PageUpdate>) =
            plan.updates.into_iter().partition(|update| {
                self.pages.contains(&update.file) || offscreen.contains(&update.file)
            });
        (PagePlan { updates: now }, held)
    }
}

#[cfg(test)]
mod tests {
    use crate::continuity::jobs::*;
    use crate::extension::pages::PageAction;

    fn update(file: &str) -> PageUpdate {
        PageUpdate {
            file: file.to_owned(),
            action: PageAction::Reload,
            style_expression: String::new(),
        }
    }

    #[test]
    fn no_expression_means_no_jobs() {
        assert_eq!(JobSettings::default().probe(None), None);
    }

    #[test]
    fn the_drivers_own_check_asks_without_any_project_job() {
        let probe = JobSettings::default().probe(Some("if (flows) return true;"));
        assert_eq!(
            probe.as_deref(),
            Some("(async () => { { if (flows) return true; } return false; })()")
        );
    }

    #[test]
    fn the_probe_calls_a_function_and_awaits_its_answer() {
        let settings = JobSettings {
            busy_when: Some("async () => true".to_owned()),
            ..JobSettings::default()
        };
        let probe = settings.probe(None).unwrap_or_default();
        assert!(probe.starts_with("(async () => { {  } const api = "));
        assert!(probe.contains(r#"search({ state: "in_progress" })"#));
        assert!(probe.contains("const probe = (async () => true);"));
        assert!(probe.contains("await (typeof probe === \"function\" ? probe() : probe)"));
    }

    #[test]
    fn only_the_pages_jobs_run_in_are_held() {
        let settings = JobSettings {
            pages: ["offscreen.html".to_owned()].into(),
            ..JobSettings::default()
        };
        let plan = PagePlan {
            updates: vec![update("popup.html"), update("offscreen.html")],
        };
        let (now, held) = settings.split(plan, &[]);
        assert_eq!(now.updates, [update("popup.html")]);
        assert_eq!(held, [update("offscreen.html")]);
    }
}
