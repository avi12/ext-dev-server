//! What a project tells the dev server about itself, read from `devserver.toml` at its root.
//! Every setting has a default, so a project without the file runs as a plain WXT extension.

mod crx;
mod jobs;
mod workspace;

pub use self::crx::CrxSettings;
pub use self::jobs::JobsConfig;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dev_hot::pages::{PagePolicy, PageSettings};
use dev_hot::swap::{ReplayEvent, SwapOrder, SwapSettings};
use serde::Deserialize;

pub use self::workspace::{package_root, shared_workspace_paths};
use crate::browser::Browser;
use crate::error::{Error, Result};

/// The file a project describes itself in, at its root.
pub const CONFIG_FILE: &str = "devserver.toml";

const DEFAULT_START_URL: &str = "about:blank";
const DEFAULT_PROFILES_DIRECTORY: &str = "user-profiles";
const DEFAULT_OUTPUT_DIRECTORY: &str = "build";
const DEFAULT_OUTPUT_TEMPLATE: &str = "{browser}-mv3-development";
const BROWSER_PLACEHOLDER: &str = "{browser}";
const DEFAULT_WATCHED: [&str; 6] = [
    "src",
    "entrypoints",
    "public",
    "wxt.config.ts",
    "package.json",
    "bun.lock",
];
const DEFAULT_BUILD_COMMAND: [&str; 5] = ["bun", "run", "wxt", "build", "--mv3"];
const DEFAULT_CHROME_PORT: u16 = 9333;
const DEFAULT_EDGE_PORT: u16 = 9336;
const DEFAULT_OPERA_PORT: u16 = 9340;
const DEFAULT_ENTRYPOINTS_DIRECTORY: &str = "src/entrypoints";
const DEFAULT_ANDROID_PACKAGE: &str = "org.mozilla.firefox";
/// As long as a rebuild waits, so a command never reads a half-written file.
const DEFAULT_SIDECAR_DEBOUNCE_MS: u64 = 800;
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
    /// Where the extension's page sources live, as `<name>/index.html` or `<name>.html`, relative
    /// to the project root; a hot page's bundle starts from the script its source names.
    pub entrypoints_directory: PathBuf,
    /// How the extension's own pages take a rebuild.
    pub pages: Pages,
    /// Firefox for Android.
    pub android: AndroidSettings,
    /// How the scripts are swapped, for extensions with no cleanup code of their own.
    pub swap: SwapConfig,
    /// The extension's long-running jobs, which no swap or reload cuts off while they run.
    pub jobs: JobsConfig,
    /// How a theme (a manifest with a `theme` key and no code) is repainted after a rebuild.
    pub theme: ThemeSettings,
    /// Programs built beside the extension, such as a native messaging host, each rerun when its
    /// own files change.
    pub sidecars: Vec<SidecarSettings>,
    /// Where `devtool crx` reads the production build and writes the packed `.crx`.
    pub crx: CrxSettings,
    /// Where the dev browsers' cloned profiles live, relative to the project root. A folder the
    /// project's own build tooling never watches (e.g. under `node_modules/.cache`) keeps a
    /// running browser's locked files out of its way.
    pub profiles_directory: PathBuf,
}

/// How a theme is repainted after a rebuild.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeSettings {
    /// The Chromium route; Firefox always installs the theme again, which repaints it in place.
    pub repaint: ThemeRepaint,
}

/// How a Chromium browser is made to repaint a rebuilt theme.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeRepaint {
    /// Load the theme again over the debugging pipe, then have a library injected into the
    /// browser the dev server launched repaint it through the browser's own theme-change
    /// handling (Windows; elsewhere the reload alone).
    #[default]
    Native,
    /// Only load the theme again over the debugging pipe.
    Reload,
}

/// A program built beside the extension (`[[sidecars]]`): its own files, its own command, and what
/// the extension's background runs once the command succeeded.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct SidecarSettings {
    /// Names it in the log.
    pub name: String,
    /// Files and folders, relative to the project root, whose edits rerun the command; `*` matches
    /// within one path segment, `**` across them, `?` one character.
    pub watch: Vec<String>,
    /// The program and its arguments, run from the project root.
    pub command: Vec<String>,
    /// Whether a project without the watched files (a submodule public clones lack, say) skips it
    /// silently.
    #[serde(default)]
    pub optional: bool,
    /// JavaScript evaluated in the extension's background once the command succeeded, such as
    /// reconnecting to the program it started.
    #[serde(default)]
    pub after: Option<String>,
    /// How long the edits have to settle before the command runs, in milliseconds.
    #[serde(default = "default_sidecar_debounce")]
    pub debounce_ms: u64,
}

const fn default_sidecar_debounce() -> u64 {
    DEFAULT_SIDECAR_DEBOUNCE_MS
}

/// How the extension's own pages (popup, options, side panel, offscreen documents...) take a
/// rebuild. A page with no entry reloads in place; a change to its stylesheets alone always swaps
/// them in place.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Pages {
    /// Pages the extension keeps open in the background, such as an offscreen document: touched
    /// only when their own output changed, and then closed for the extension to make again.
    pub keep_alive: BTreeSet<String>,
    /// Each page's policy by its path in the build (`"popup.html" = "hot"`): `reload` reloads it in
    /// place keeping its scroll position, `hot` swaps changed Svelte components keeping state.
    #[serde(flatten)]
    pub policies: BTreeMap<String, PagePolicy>,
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
            theme: ThemeSettings::default(),
            entrypoints_directory: PathBuf::from(DEFAULT_ENTRYPOINTS_DIRECTORY),
            pages: Pages::default(),
            android: AndroidSettings::default(),
            swap: SwapConfig::default(),
            jobs: JobsConfig::default(),
            sidecars: Vec::new(),
            crx: CrxSettings::default(),
            profiles_directory: PathBuf::from(DEFAULT_PROFILES_DIRECTORY),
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
    /// Reads `devserver.toml` from the first of `roots` that has one, or the defaults when none
    /// does: a monorepo package's own file, then the workspace's.
    pub fn read_first(roots: &[&Path]) -> Result<Self> {
        let found = roots.iter().find(|root| root.join(CONFIG_FILE).is_file());
        found.map_or_else(|| Ok(Self::default()), |root| Self::read(root))
    }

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

    /// What the hot loop needs to know about the pages, for a project at `root` built for `browser`.
    pub fn page_settings(&self, root: &Path, browser: Browser) -> PageSettings {
        PageSettings {
            policies: self.pages.policies.clone(),
            keep_alive: self.pages.keep_alive.clone(),
            project_root: root.to_path_buf(),
            entrypoints_directory: root.join(&self.entrypoints_directory),
            browser: browser.slug().to_owned(),
        }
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
    fn pages_take_a_policy_each_and_a_keep_alive_list() -> Result<()> {
        let text = "[pages]\n\"popup.html\" = \"hot\"\n\"options.html\" = \"reload\"\nkeep-alive = [\"offscreen.html\"]";
        let project: Project =
            toml::from_str(text).map_err(|error| Error::Config(error.to_string()))?;
        let settings = project.page_settings(Path::new("/p"), Browser::Chrome);
        assert_eq!(settings.policy("popup.html"), PagePolicy::Hot);
        assert_eq!(settings.policy("options.html"), PagePolicy::Reload);
        assert_eq!(settings.policy("sidepanel.html"), PagePolicy::Reload);
        assert!(settings.keep_alive.contains("offscreen.html"));
        assert_eq!(
            settings.entrypoints_directory,
            Path::new("/p/src/entrypoints")
        );
        assert!(toml::from_str::<Project>("[pages]\n\"popup.html\" = \"fast\"").is_err());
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
    fn sidecars_are_read_with_their_defaults() -> Result<()> {
        let text = r#"
            [[sidecars]]
            name = "companion"
            watch = ["companion/src", "companion/**/*.rs"]
            command = ["bun", "run", "journeys"]
            optional = true
            after = "globalThis.reconnect?.()"

            [[sidecars]]
            name = "plain"
            watch = ["native"]
            command = ["cargo", "build"]
        "#;
        let project: Project =
            toml::from_str(text).map_err(|error| Error::Config(error.to_string()))?;
        let [companion, plain] = project.sidecars.as_slice() else {
            return Err(Error::Config("two sidecars".to_owned()));
        };
        assert_eq!(companion.command, ["bun", "run", "journeys"]);
        assert!(companion.optional);
        assert_eq!(companion.after.as_deref(), Some("globalThis.reconnect?.()"));
        assert!(!plain.optional);
        assert_eq!(plain.after, None);
        assert_eq!(plain.debounce_ms, DEFAULT_SIDECAR_DEBOUNCE_MS);
        assert_eq!(Project::default().sidecars, []);
        let misspelled = "[[sidecars]]
name = \"x\"
watch = []
command = []
run-after = \"\"";
        assert!(toml::from_str::<Project>(misspelled).is_err());
        let nameless = "[[sidecars]]
watch = []
command = []";
        assert!(toml::from_str::<Project>(nameless).is_err());
        Ok(())
    }

    #[test]
    fn an_unknown_setting_is_an_error() {
        assert!(toml::from_str::<Project>("start_url = \"x\"").is_err());
    }
}
