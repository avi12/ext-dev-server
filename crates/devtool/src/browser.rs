//! The dev browsers: what differs between them, and how each is launched.

pub(crate) mod android;
pub(crate) mod chromium;
pub(crate) mod firefox;
mod startup;
pub(crate) mod theme;

use std::path::Path;
use std::sync::Arc;

use crate::profile::Environment;
use crate::project::Project;
use dev_hot::extension::refresh::PageRefresh;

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

    /// Whether the browser is Firefox, desktop's or Android's.
    pub const fn is_firefox(self) -> bool {
        matches!(self, Self::Firefox | Self::FirefoxAndroid)
    }

    /// How the browser takes an extension theme (a manifest `theme` key), the one place that says
    /// which browsers can apply one.
    pub const fn theme_support(self) -> ThemeSupport {
        match self {
            Self::Chrome | Self::Edge => ThemeSupport::Chromium,
            Self::Firefox => ThemeSupport::Firefox,
            Self::Opera | Self::FirefoxAndroid => ThemeSupport::None,
        }
    }
}

/// How a browser takes an extension theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeSupport {
    /// Loaded again over the debugging pipe, which rebuilds its theme pack and repaints; the
    /// native repaint library can be loaded into it on Windows.
    Chromium,
    /// Installed again as a temporary add-on, which replaces the running theme in place.
    Firefox,
    /// The browser can't apply extension themes at all.
    None,
}

/// What a launch needs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Launch<'a> {
    pub(crate) browser: Browser,
    pub(crate) project: &'a Project,
    pub(crate) profile_directory: &'a Path,
    pub(crate) extension_directory: &'a Path,
    pub(crate) environment: &'a Arc<Environment>,
    /// The build the browser starts with.
    pub(crate) loaded: &'a PageRefresh,
}

/// The flag that makes the browser speak `LANG`, when it asks for another than English.
fn language_argument(environment: &Environment) -> Option<String> {
    environment
        .get(LANGUAGE_VARIABLE)
        .filter(|language| *language != DEFAULT_LANGUAGE)
        .map(|language| format!("--lang={language}"))
}
