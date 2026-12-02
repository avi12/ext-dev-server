//! `[android]`: Firefox for Android's app and start page.

use serde::Deserialize;

pub(super) const DEFAULT_ANDROID_PACKAGE: &str = "org.mozilla.firefox";

/// Firefox for Android: which app on the device, and where it opens.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct AndroidSettings {
    /// The app's package: the release is `org.mozilla.firefox`, Nightly `org.mozilla.fenix`.
    pub package: String,
    /// The page the app opens on, in place of the project's `start-url`.
    pub start_url: Option<String>,
}

impl Default for AndroidSettings {
    fn default() -> Self {
        Self {
            package: DEFAULT_ANDROID_PACKAGE.to_owned(),
            start_url: None,
        }
    }
}
