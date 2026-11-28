//! `[resume]`: the extension's ranged downloads whose upstream connection the dev server owns, so
//! their bytes survive an extension reload.

use dev_hot::resume::{ProgressField, RestartSettings, ResumeSettings};
use serde::Deserialize;

/// The downloads carried across an extension reload; off unless `urls` names some.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct ResumeConfig {
    /// URL patterns (`*` and `?` wildcards) of the ranged downloads; not on Firefox for Android.
    pub urls: Vec<String>,
    /// The query parameters naming a download's content, whatever else its URL carries; without
    /// any, the whole URL names it.
    pub identity: Vec<String>,
    /// URL patterns of the SABR (`YouTube` `POST` streaming) requests whose media segments are kept
    /// and reused, Chromium only.
    pub sabr: Vec<String>,
    /// The `type` of each runtime message starting a job started again after an extension
    /// reload; not on Firefox for Android.
    pub requests: Vec<String>,
    /// A function of such a message and its sender naming its job while it runs.
    pub running: String,
    /// The stored numbers kept from going backwards when a job starts again.
    pub progress: Vec<ProgressField>,
}

impl ResumeConfig {
    /// The settings the browser driver carries the downloads by.
    pub fn settings(&self) -> ResumeSettings {
        ResumeSettings {
            urls: self.urls.clone(),
            identity: self.identity.clone(),
            sabr: self.sabr.clone(),
            restart: RestartSettings {
                requests: self.requests.clone(),
                running: self.running.clone(),
                progress: self.progress.clone(),
            },
        }
    }
}
