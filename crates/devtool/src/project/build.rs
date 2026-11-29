//! `[build]`: the build command and its environment.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::browser::Browser;

pub(super) const DEFAULT_BUILD_COMMAND: [&str; 5] = ["bun", "run", "wxt", "build", "--mv3"];
/// WXT's flags naming the manifest version a command builds.
const MANIFEST_VERSION_FLAGS: [(&str, u8); 2] = [("--mv2", 2), ("--mv3", 3)];
/// A command running WXT with neither flag gets WXT's own choice per browser.
const WXT_PROGRAM: &str = "wxt";
/// What WXT builds for Firefox unasked.
const WXT_FIREFOX_MANIFEST_VERSION: u8 = 2;
const DEFAULT_MANIFEST_VERSION: u8 = 3;

/// How the extension is built.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BuildSettings {
    /// The build command; `--browser <name> --mode development` is appended.
    pub command: Vec<String>,
    /// Extra environment variables for the build.
    pub env: BTreeMap<String, String>,
}

impl Default for BuildSettings {
    fn default() -> Self {
        Self {
            command: DEFAULT_BUILD_COMMAND.map(str::to_owned).to_vec(),
            env: BTreeMap::new(),
        }
    }
}

impl BuildSettings {
    /// The manifest version the command builds for `browser`, as far as the command tells: its
    /// `--mv2` or `--mv3`, else WXT's default for the browser when it runs WXT, else 3.
    pub(super) fn manifest_version(&self, browser: Browser) -> u8 {
        let flagged = MANIFEST_VERSION_FLAGS
            .iter()
            .find(|(flag, _)| self.command.iter().any(|argument| argument == flag));
        if let Some((_flag, version)) = flagged {
            return *version;
        }
        let is_wxt = self.command.iter().any(|argument| argument == WXT_PROGRAM);
        let is_firefox = matches!(browser, Browser::Firefox | Browser::FirefoxAndroid);
        let is_wxt_firefox = is_wxt && is_firefox;
        if is_wxt_firefox {
            return WXT_FIREFOX_MANIFEST_VERSION;
        }
        DEFAULT_MANIFEST_VERSION
    }
}
