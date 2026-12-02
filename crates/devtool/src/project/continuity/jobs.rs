//! `[jobs]`: the extension's long-running work (a download, an export), which no swap or reload
//! cuts off while it runs.

use std::collections::BTreeSet;
use std::time::Duration;

use dev_hot::continuity::jobs::{JobSettings, DEFAULT_IDLE_CHECK, DEFAULT_MAX_HOLD};
use serde::Deserialize;

const SECONDS_PER_MINUTE: u64 = 60;

/// The extension's long-running jobs.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct JobsConfig {
    /// An expression evaluated in the background that is truthy, or resolves truthy, while a job
    /// runs; a function is called first. Without it the extension has no jobs to keep.
    pub busy_when: Option<String>,
    /// Extension pages the jobs run in, never reloaded or closed while one runs; the `keep-alive`
    /// pages always count.
    pub pages: BTreeSet<String>,
    /// How often a held change asks whether the jobs ended, in milliseconds.
    pub idle_check_ms: u64,
    /// How long a change is held at most before it is applied anyway, in minutes.
    pub max_hold_minutes: u64,
}

impl Default for JobsConfig {
    fn default() -> Self {
        Self {
            busy_when: None,
            pages: BTreeSet::new(),
            idle_check_ms: u64::try_from(DEFAULT_IDLE_CHECK.as_millis()).unwrap_or(u64::MAX),
            max_hold_minutes: DEFAULT_MAX_HOLD.as_secs() / SECONDS_PER_MINUTE,
        }
    }
}

impl JobsConfig {
    /// The settings the hot loop keeps the jobs by; `keep_alive` pages run jobs too.
    pub fn settings(&self, keep_alive: &BTreeSet<String>) -> JobSettings {
        JobSettings {
            busy_when: self.busy_when.clone(),
            pages: self.pages.union(keep_alive).cloned().collect(),
            idle_check: Duration::from_millis(self.idle_check_ms),
            max_hold: Duration::from_secs(self.max_hold_minutes.saturating_mul(SECONDS_PER_MINUTE)),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::project::continuity::jobs::*;

    #[test]
    fn the_defaults_keep_no_jobs() {
        let settings = JobsConfig::default().settings(&BTreeSet::new());
        assert_eq!(settings, JobSettings::default());
    }

    #[test]
    fn keep_alive_pages_run_jobs_too() -> Result<(), toml::de::Error> {
        let config: JobsConfig = toml::from_str(
            "busy-when = \"isBusy()\"\npages = [\"worker.html\"]\nidle-check-ms = 500\nmax-hold-minutes = 5",
        )?;
        let settings = config.settings(&["offscreen.html".to_owned()].into());
        assert_eq!(settings.busy_when.as_deref(), Some("isBusy()"));
        assert_eq!(
            settings.pages,
            ["offscreen.html".to_owned(), "worker.html".to_owned()].into()
        );
        assert_eq!(settings.idle_check, Duration::from_millis(500));
        assert_eq!(settings.max_hold, Duration::from_secs(300));
        Ok(())
    }
}
