//! What a project tells the dev server about itself, read from `devserver.toml` at its root.
//! Every setting has a default, so a project without the file runs as a plain WXT extension.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dev_hot::swap::{ReplayEvent, SwapOrder, SwapSettings};
use serde::Deserialize;

use crate::browser::Browser;
use crate::error::{Error, Result};

/// The file a project describes itself in, at its root.
pub const CONFIG_FILE: &str = "devserver.toml";

const DEFAULT_START_URL: &str = "about:blank";
const DEFAULT_OUTPUT_DIRECTORY: &str = "build";
const DEFAULT_OUTPUT_TEMPLATE: &str = "{browser}-mv3-development";
const BROWSER_PLACEHOLDER: &str = "{browser}";
const DEFAULT_WATCHED: [&str; 4] = ["src", "wxt.config.ts", "package.json", "bun.lock"];
const DEFAULT_BUILD_COMMAND: [&str; 5] = ["bun", "run", "wxt", "build", "--mv3"];
const DEFAULT_CHROME_PORT: u16 = 9333;
const DEFAULT_EDGE_PORT: u16 = 9336;
const DEFAULT_OPERA_PORT: u16 = 9340;
const DEFAULT_ANDROID_PACKAGE: &str = "org.mozilla.firefox";
/// The globals extensions commonly wrap, restored when the copy that wrapped them is released.
const DEFAULT_RESTORED_GLOBALS: [&str; 5] = [
    "fetch",
    "XMLHttpRequest.prototype.open",
    "XMLHttpRequest.prototype.send",
    "history.pushState",
    "history.replaceState",
];

/// The project's settings.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Project {
    /// The page every dev browser opens on.
    pub start_url: String,
    /// Where the build writes, relative to the project root.
    pub output_directory: PathBuf,
    /// The build's folder for one browser inside `output_directory`; `{browser}` is its name.
    pub output_template: String,
    /// Files and folders whose edits trigger a rebuild; the `.env` cascade is always watched.
    pub watch: Vec<String>,
    /// How the extension is built.
    pub build: BuildSettings,
    /// The preferred debugging port per Chromium browser; the next free one is taken when busy.
    pub ports: Ports,
    /// Extra command-line switches for every Chromium browser.
    pub chromium_args: Vec<String>,
    /// Firefox for Android.
    pub android: AndroidSettings,
    /// How the scripts are swapped, for extensions with no cleanup code of their own.
    pub swap: SwapConfig,
}

/// Firefox for Android: which app on the device, and where it opens.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct AndroidSettings {
    /// The app's package: the release is `org.mozilla.firefox`, Nightly `org.mozilla.fenix`.
    pub package: String,
    /// The page the app opens on, in place of the project's `start-url`.
    pub start_url: Option<String>,
}

/// How the scripts are swapped. Every default is the plain swap, for extensions that retire their
/// own old copies (as WXT's content script context does).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct SwapConfig {
    /// Whether the page's own world keeps a ledger of what each copy of the extension's scripts
    /// leaves running there (listeners, observers, timers, channels, overwritten globals), so an
    /// old copy is released with no cleanup code of its own.
    pub track_main_world: bool,
    /// `old-first` releases the old copy before the new one runs; `new-first` runs the new copy,
    /// then releases the old one.
    pub order: SwapOrder,
    /// Events a script waits for that already fired, fired again at the new copy's listeners.
    pub replay_events: Vec<ReplayEvent>,
    /// Elements an old copy leaves on the page, removed before the new copy runs.
    pub cleanup_selectors: Vec<String>,
    /// Content scripts that can't run twice in one document: a tab running one is reloaded.
    pub reload_tabs_for: Vec<String>,
    /// Content scripts that run again in every open page after the background is swapped.
    pub rerun_after_background_swap: Vec<String>,
    /// Whether the swapped background gets the `onInstalled` (`reason: "update"`) a reload fires.
    pub fire_installed_event: bool,
    /// Scripts the extension injects into the page's own world itself (`scripting.executeScript`),
    /// swapped into the pages that run them; they need the ledger, which they turn on.
    pub injected_scripts: Vec<String>,
    /// Globals of the page's own world restored when the copy that overwrote them is released.
    pub restore_globals: Vec<String>,
}

/// How the extension is built.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BuildSettings {
    /// The build command; `--browser <name> --mode development` is appended.
    pub command: Vec<String>,
    /// Extra environment variables for the build.
    pub env: BTreeMap<String, String>,
}

/// The preferred debugging port per Chromium browser.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ports {
    /// Chrome's port.
    pub chrome: u16,
    /// Edge's port.
    pub edge: u16,
    /// Opera's port.
    pub opera: u16,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            start_url: DEFAULT_START_URL.to_owned(),
            output_directory: PathBuf::from(DEFAULT_OUTPUT_DIRECTORY),
            output_template: DEFAULT_OUTPUT_TEMPLATE.to_owned(),
            watch: DEFAULT_WATCHED.map(str::to_owned).to_vec(),
            build: BuildSettings::default(),
            ports: Ports::default(),
            chromium_args: Vec::new(),
            android: AndroidSettings::default(),
            swap: SwapConfig::default(),
        }
    }
}

impl Default for AndroidSettings {
    fn default() -> Self {
        Self {
            package: DEFAULT_ANDROID_PACKAGE.to_owned(),
            start_url: None,
        }
    }
}

impl Default for SwapConfig {
    fn default() -> Self {
        Self {
            track_main_world: false,
            order: SwapOrder::OldFirst,
            replay_events: Vec::new(),
            cleanup_selectors: Vec::new(),
            reload_tabs_for: Vec::new(),
            rerun_after_background_swap: Vec::new(),
            fire_installed_event: true,
            injected_scripts: Vec::new(),
            restore_globals: DEFAULT_RESTORED_GLOBALS.map(str::to_owned).to_vec(),
        }
    }
}

impl SwapConfig {
    /// The settings the hot loop swaps with.
    pub fn settings(&self) -> Arc<SwapSettings> {
        Arc::new(SwapSettings {
            is_main_world_tracked: self.track_main_world,
            order: self.order,
            replay_events: self.replay_events.clone(),
            cleanup_selectors: self.cleanup_selectors.clone(),
            reload_tabs_for: self.reload_tabs_for.clone(),
            rerun_after_background_swap: self.rerun_after_background_swap.clone(),
            is_installed_event_skipped: !self.fire_installed_event,
            injected_scripts: self.injected_scripts.clone(),
            restored_globals: self.restore_globals.clone(),
        })
    }
}

impl Default for BuildSettings {
    fn default() -> Self {
        Self {
            command: DEFAULT_BUILD_COMMAND.map(str::to_owned).to_vec(),
            env: BTreeMap::new(),
        }
    }
}

impl Default for Ports {
    fn default() -> Self {
        Self {
            chrome: DEFAULT_CHROME_PORT,
            edge: DEFAULT_EDGE_PORT,
            opera: DEFAULT_OPERA_PORT,
        }
    }
}

impl Project {
    /// Reads `devserver.toml` under `root`, or the defaults when there is none.
    pub fn read(root: &Path) -> Result<Self> {
        let path = root.join(CONFIG_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => return Err(error.into()),
        };
        toml::from_str(&text).map_err(|error| Error::Config(format!("{CONFIG_FILE}: {error}")))
    }

    /// The build's folder for `browser`.
    pub fn output_directory(&self, root: &Path, browser: Browser) -> PathBuf {
        let folder = self
            .output_template
            .replace(BROWSER_PLACEHOLDER, browser.build_target());
        root.join(&self.output_directory).join(folder)
    }

    /// The page Firefox for Android opens on.
    pub fn android_start_url(&self) -> &str {
        self.android.start_url.as_deref().unwrap_or(&self.start_url)
    }

    /// The preferred debugging port of a Chromium `browser`.
    pub const fn port(&self, browser: Browser) -> u16 {
        match browser {
            Browser::Edge => self.ports.edge,
            Browser::Opera => self.ports.opera,
            Browser::Chrome | Browser::Firefox | Browser::FirefoxAndroid => self.ports.chrome,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::project::*;

    #[test]
    fn a_partial_file_keeps_the_other_defaults() -> Result<()> {
        let project: Project =
            toml::from_str("start-url = \"https://example.com\"\n[ports]\nchrome = 9240")
                .map_err(|error| Error::Config(error.to_string()))?;
        assert_eq!(project.start_url, "https://example.com");
        assert_eq!(project.ports.chrome, 9240);
        assert_eq!(project.ports.opera, DEFAULT_OPERA_PORT);
        assert_eq!(project.build.command, DEFAULT_BUILD_COMMAND);
        assert_eq!(
            project.output_directory(Path::new("/p"), Browser::Edge),
            Path::new("/p/build/edge-mv3-development")
        );
        Ok(())
    }

    #[test]
    fn android_falls_back_to_the_project_start_url_and_builds_for_firefox() -> Result<()> {
        let parse = |text: &str| {
            toml::from_str::<Project>(text).map_err(|error| Error::Config(error.to_string()))
        };
        let inherited = parse("start-url = \"https://a.test\"")?;
        assert_eq!(inherited.android_start_url(), "https://a.test");
        assert_eq!(inherited.android.package, DEFAULT_ANDROID_PACKAGE);
        let own =
            parse("[android]\npackage = \"org.mozilla.firefox\"\nstart-url = \"https://m.test\"")?;
        assert_eq!(own.android_start_url(), "https://m.test");
        assert_eq!(own.android.package, "org.mozilla.firefox");
        assert_eq!(
            own.output_directory(Path::new("/p"), Browser::FirefoxAndroid),
            Path::new("/p/build/firefox-mv3-development")
        );
        Ok(())
    }

    #[test]
    fn swap_settings_default_to_the_plain_swap() {
        let settings = Project::default().swap.settings();
        assert_eq!(settings.order, SwapOrder::OldFirst);
        assert!(!settings.is_ledger_kept());
        assert!(!settings.is_installed_event_skipped);
        assert_eq!(settings.restored_globals, DEFAULT_RESTORED_GLOBALS);
    }

    #[test]
    fn swap_settings_are_read_in_kebab_case() -> Result<()> {
        let text = r#"
            [swap]
            track-main-world = true
            order = "new-first"
            cleanup-selectors = ["[data-cover]"]
            reload-tabs-for = ["content-scripts/main-world.js"]
            rerun-after-background-swap = ["content-scripts/music.js"]
            fire-installed-event = false
            injected-scripts = ["youtube-page.js"]
            restore-globals = ["fetch"]

            [[swap.replay-events]]
            script = "content-scripts/document-worker.js"
            target = "document"
            type = "yt-navigate-finish"
        "#;
        let project: Project =
            toml::from_str(text).map_err(|error| Error::Config(error.to_string()))?;
        let settings = project.swap.settings();
        assert!(settings.is_main_world_tracked);
        assert_eq!(settings.order, SwapOrder::NewFirst);
        assert!(settings.is_installed_event_skipped);
        assert!(settings.is_reloaded_for("content-scripts/main-world.js"));
        assert_eq!(settings.restored_globals, ["fetch"]);
        let replay = settings
            .replays_of("content-scripts/document-worker.js")
            .next();
        assert_eq!(
            replay.map(|event| event.kind.as_str()),
            Some("yt-navigate-finish")
        );
        Ok(())
    }

    #[test]
    fn a_misspelled_swap_value_is_an_error() {
        assert!(toml::from_str::<Project>("[swap]\norder = \"newest-first\"").is_err());
        let replay = "[[swap.replay-events]]\nscript = \"a.js\"\ntarget = \"body\"\ntype = \"x\"";
        assert!(toml::from_str::<Project>(replay).is_err());
    }

    #[test]
    fn an_unknown_setting_is_an_error() {
        assert!(toml::from_str::<Project>("start_url = \"x\"").is_err());
    }
}
