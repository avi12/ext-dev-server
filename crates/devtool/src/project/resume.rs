//! `[resume]`: the extension's ranged downloads whose upstream connection the dev server owns, so
//! their bytes survive an extension reload.

use dev_hot::resume::ResumeSettings;
use serde::Deserialize;

/// The downloads carried across an extension reload; off unless `urls` names some.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct ResumeConfig {
    /// URL patterns (`*` and `?` wildcards) of the ranged downloads, Chromium only.
    pub urls: Vec<String>,
    /// The query parameters naming a download's content, whatever else its URL carries; without
    /// any, the whole URL names it.
    pub identity: Vec<String>,
}

impl ResumeConfig {
    /// The settings the browser driver carries the downloads by.
    pub fn settings(&self) -> ResumeSettings {
        ResumeSettings {
            urls: self.urls.clone(),
            identity: self.identity.clone(),
        }
    }
}
