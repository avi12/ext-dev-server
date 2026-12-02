//! What a project tells the dev server about itself, read from `devserver.toml` at its root.
//! Every setting has a default, so a project without the file runs as a plain WXT extension.

mod android;
mod build;
mod continuity;
mod crx;
mod pages;
mod ports;
mod sidecar;
mod workspace;

pub use self::android::AndroidSettings;
pub use self::build::BuildSettings;
pub use self::continuity::jobs::JobsConfig;
pub use self::continuity::resume::ResumeConfig;
pub use self::continuity::swap::SwapConfig;
pub use self::crx::CrxSettings;
pub use self::pages::Pages;
pub use self::ports::Ports;
pub use self::sidecar::SidecarSettings;

use std::path::{Path, PathBuf};

use dev_hot::extension::pages::PageSettings;
use serde::Deserialize;

pub use self::workspace::{package_root, shared_workspace_paths};
use crate::browser::Browser;
use crate::error::{Error, Result};

/// The file a project describes itself in, at its root.
pub const CONFIG_FILE: &str = "devserver.toml";

const DEFAULT_START_URL: &str = "about:blank";
const DEFAULT_PROFILES_DIRECTORY: &str = "user-profiles";
const DEFAULT_OUTPUT_DIRECTORY: &str = "build";
const DEFAULT_OUTPUT_TEMPLATE: &str = "{browser}-mv{manifest-version}-development";
const BROWSER_PLACEHOLDER: &str = "{browser}";
const MANIFEST_VERSION_PLACEHOLDER: &str = "{manifest-version}";
const DEFAULT_WATCHED: [&str; 6] = [
    "src",
    "entrypoints",
    "public",
    "wxt.config.ts",
    "package.json",
    "bun.lock",
];
const DEFAULT_ENTRYPOINTS_DIRECTORY: &str = "src/entrypoints";
/// The project's settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Project {
    /// The page every dev browser opens on.
    pub start_url: String,
    /// Where the build writes, relative to the project root.
    pub output_directory: PathBuf,
    /// The build's folder for one browser inside `output_directory`; `{browser}` is its name and
    /// `{manifest-version}` the one the build command builds for it.
    pub output_template: String,
    /// Files and folders whose edits trigger a rebuild; the `.env` cascade is always watched.
    pub watch: Vec<String>,
    /// How the extension is built.
    pub build: BuildSettings,
    /// The preferred debugging port per Chromium browser; the next free one is taken when busy.
    pub ports: Ports,
    /// Extra command-line switches for every Chromium browser.
    pub chromium_args: Vec<String>,
    /// Lets the Edge dev browser sign in and sync, which it is kept from by default.
    #[serde(rename = "edge-sign-in")]
    pub is_edge_sign_in_allowed: bool,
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
    /// Ranged downloads whose bytes outlive an extension reload.
    pub resume: ResumeConfig,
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
            is_edge_sign_in_allowed: false,
            entrypoints_directory: PathBuf::from(DEFAULT_ENTRYPOINTS_DIRECTORY),
            pages: Pages::default(),
            android: AndroidSettings::default(),
            swap: SwapConfig::default(),
            jobs: JobsConfig::default(),
            resume: ResumeConfig::default(),
            sidecars: Vec::new(),
            crx: CrxSettings::default(),
            profiles_directory: PathBuf::from(DEFAULT_PROFILES_DIRECTORY),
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
        let manifest_version = self.build.manifest_version(browser).to_string();
        let folder = self
            .output_template
            .replace(BROWSER_PLACEHOLDER, browser.build_target())
            .replace(MANIFEST_VERSION_PLACEHOLDER, &manifest_version);
        root.join(&self.output_directory).join(folder)
    }

    /// What the hot loop needs to know about the pages, for a project at `root` built for `browser`.
    pub fn page_settings(&self, root: &Path, browser: Browser) -> PageSettings {
        PageSettings {
            policies: self.pages.policies.clone(),
            keep_alive: self.pages.keep_alive.clone(),
            project_root: root.to_path_buf(),
            entrypoints_directory: root.join(&self.entrypoints_directory),
            browser: browser.build_target().to_owned(),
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
    use dev_hot::extension::pages::PagePolicy;

    use crate::project::android::DEFAULT_ANDROID_PACKAGE;
    use crate::project::build::DEFAULT_BUILD_COMMAND;
    use crate::project::ports::DEFAULT_OPERA_PORT;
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
    fn the_output_folder_follows_the_manifest_version_the_command_builds() -> Result<()> {
        let second = r#"["bun", "run", "wxt", "build", "--mv2"]"#;
        let unflagged = r#"["bun", "run", "wxt", "build"]"#;
        let own = r#"["bun", "run", "build"]"#;
        for (command, browser, expected) in [
            (second, Browser::Firefox, "firefox-mv2-development"),
            (unflagged, Browser::Firefox, "firefox-mv2-development"),
            (
                unflagged,
                Browser::FirefoxAndroid,
                "firefox-mv2-development",
            ),
            (unflagged, Browser::Chrome, "chrome-mv3-development"),
            (own, Browser::Firefox, "firefox-mv3-development"),
        ] {
            let text = format!("[build]\ncommand = {command}");
            let project: Project =
                toml::from_str(&text).map_err(|error| Error::Config(error.to_string()))?;
            let folder = project.output_directory(Path::new("/p"), browser);
            assert_eq!(folder, Path::new("/p/build").join(expected));
        }
        Ok(())
    }

    #[test]
    fn an_unknown_setting_is_an_error() {
        assert!(toml::from_str::<Project>("start_url = \"x\"").is_err());
    }
}
