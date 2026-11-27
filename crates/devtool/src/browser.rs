//! The dev browsers: what differs between them, and how each is launched.

pub(crate) mod android;
pub(crate) mod chromium;
pub(crate) mod firefox;
mod startup;

use std::path::Path;

use crate::profile::Environment;
use crate::project::Project;

const LANGUAGE_VARIABLE: &str = "LANG";
const DEFAULT_LANGUAGE: &str = "en";

/// A browser the dev server can run the extension in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Browser {
    /// Google Chrome.
    Chrome,
    /// Microsoft Edge.
    Edge,
    /// Opera.
    Opera,
    /// Mozilla Firefox (desktop).
    Firefox,
    /// Firefox for Android on a device or emulator, over adb.
    FirefoxAndroid,
}

impl Browser {
    /// The browser's display name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Chrome => "Chrome",
            Self::Edge => "Edge",
            Self::Opera => "Opera",
            Self::Firefox => "Firefox",
            Self::FirefoxAndroid => "Firefox for Android",
        }
    }

    /// Names the profile and the dev log.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::FirefoxAndroid => "firefox-android",
            Self::Chrome | Self::Edge | Self::Opera | Self::Firefox => self.build_target(),
        }
    }

    /// The browser WXT builds for, which also names the build's folder.
    pub const fn build_target(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Edge => "edge",
            Self::Opera => "opera",
            Self::Firefox | Self::FirefoxAndroid => "firefox",
        }
    }
}

/// What a launch needs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Launch<'a> {
    pub(crate) browser: Browser,
    pub(crate) project: &'a Project,
    pub(crate) profile_directory: &'a Path,
    pub(crate) extension_directory: &'a Path,
    pub(crate) environment: &'a Environment,
}

/// The flag that makes the browser speak `LANG`, when it asks for another than English.
fn language_argument(environment: &Environment) -> Option<String> {
    environment
        .get(LANGUAGE_VARIABLE)
        .filter(|language| *language != DEFAULT_LANGUAGE)
        .map(|language| format!("--lang={language}"))
}
