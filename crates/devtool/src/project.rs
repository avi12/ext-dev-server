//! What a project tells the dev server about itself, read from `devserver.toml` at its root.
//! Every setting has a default, so a project without the file runs as a plain WXT extension.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use dev_hot::pages::{PagePolicy, PageSettings};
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
const DEFAULT_ENTRYPOINTS_DIRECTORY: &str = "src/entrypoints";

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
            entrypoints_directory: PathBuf::from(DEFAULT_ENTRYPOINTS_DIRECTORY),
            pages: Pages::default(),
        }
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
            .replace(BROWSER_PLACEHOLDER, browser.slug());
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

    /// The preferred debugging port of a Chromium `browser`.
    pub const fn port(&self, browser: Browser) -> u16 {
        match browser {
            Browser::Edge => self.ports.edge,
            Browser::Opera => self.ports.opera,
            Browser::Chrome | Browser::Firefox => self.ports.chrome,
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
    fn an_unknown_setting_is_an_error() {
        assert!(toml::from_str::<Project>("start_url = \"x\"").is_err());
    }
}
