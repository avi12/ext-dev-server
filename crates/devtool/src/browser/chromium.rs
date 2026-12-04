//! The installed Chrome, Edge or Opera on its dev profile, loaded with the extension over the
//! browser's debugging pipe and driven over its debugging port.

mod attach;
mod pipe;
mod switches;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use dev_hot::driver::cdp::CdpClient;
use dev_hot::extension::refresh::{PageRefresh, MANIFEST_FILE};
use dev_hot::types::Port;
use serde::Deserialize;
use tokio::process::Child;

pub(crate) use self::attach::attach;
use crate::browser::startup::claim_port;
use crate::browser::{language_argument, Browser, Launch};
use crate::error::{Error, Result};
use crate::launcher::log_event;
use crate::profile::{self, Environment, CHROMIUM_PROFILE_NAME};

const BINARY_OVERRIDE_SUFFIX: &str = "_PATH";
const OPERA_BINARY: &str = "opera.exe";
const CHROME_WINDOWS_BINARY: &str = "Google/Chrome/Application/chrome.exe";
const EDGE_WINDOWS_BINARY: &str = "Microsoft/Edge/Application/msedge.exe";
const WINDOWS_INSTALL_ROOTS: [&str; 3] = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"];
const CHROME_MAC_BINARY: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const EDGE_MAC_BINARY: &str = "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge";
const OPERA_MAC_BINARY: &str = "/Applications/Opera.app/Contents/MacOS/Opera";
const CHROME_LINUX_BINARY: &str = "google-chrome";
const EDGE_LINUX_BINARY: &str = "microsoft-edge";
const OPERA_LINUX_BINARY: &str = "opera";

#[derive(Deserialize)]
struct ManifestName {
    name: String,
    /// Present on a theme.
    theme: Option<serde_json::Value>,
}

impl ManifestName {
    fn read(extension_directory: &Path) -> Result<Self> {
        let manifest = std::fs::read_to_string(extension_directory.join(MANIFEST_FILE))?;
        Ok(serde_json::from_str(&manifest)?)
    }
}

fn version_numbers(name: &str) -> Option<Vec<u64>> {
    name.split('.').map(|part| part.parse().ok()).collect()
}

/// The newest versioned folder: the `opera.exe` at the install root is a launcher that hands off to
/// it and exits, which would read as the browser closing.
fn newest_version_directory(install: &Path) -> Option<PathBuf> {
    std::fs::read_dir(install)
        .ok()?
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let numbers = version_numbers(entry.file_name().to_str()?)?;
            Some((numbers, entry.path()))
        })
        .max()
        .map(|(_numbers, path)| path)
}

/// `<BROWSER>_PATH` (e.g. `EDGE_PATH`), which points at a browser installed somewhere unusual.
fn overridden_binary(browser: Browser, environment: &Environment) -> Option<PathBuf> {
    let variable = format!("{}{BINARY_OVERRIDE_SUFFIX}", browser.slug().to_uppercase());
    environment.get(&variable).map(PathBuf::from)
}

fn windows_binary(browser: Browser, environment: &Environment) -> Option<PathBuf> {
    let installed_under = |relative: &str| {
        WINDOWS_INSTALL_ROOTS
            .iter()
            .map(|root| environment.directory(root).join(relative))
            .find(|candidate| candidate.is_file())
    };
    match browser {
        Browser::Opera => {
            let install = environment.directory("LOCALAPPDATA").join("Programs/Opera");
            newest_version_directory(&install).map(|directory| directory.join(OPERA_BINARY))
        }
        Browser::Edge => installed_under(EDGE_WINDOWS_BINARY),
        Browser::Chrome | Browser::Firefox | Browser::FirefoxAndroid => {
            installed_under(CHROME_WINDOWS_BINARY)
        }
    }
}

const fn unix_binary(browser: Browser) -> &'static str {
    let is_mac = cfg!(target_os = "macos");
    match (browser, is_mac) {
        (Browser::Opera, true) => OPERA_MAC_BINARY,
        (Browser::Opera, false) => OPERA_LINUX_BINARY,
        (Browser::Edge, true) => EDGE_MAC_BINARY,
        (Browser::Edge, false) => EDGE_LINUX_BINARY,
        (Browser::Chrome | Browser::Firefox | Browser::FirefoxAndroid, true) => CHROME_MAC_BINARY,
        (Browser::Chrome | Browser::Firefox | Browser::FirefoxAndroid, false) => {
            CHROME_LINUX_BINARY
        }
    }
}

pub(crate) fn find_binary(browser: Browser, environment: &Environment) -> Result<PathBuf> {
    let found = overridden_binary(browser, environment).or_else(|| {
        if cfg!(windows) {
            return windows_binary(browser, environment);
        }
        Some(PathBuf::from(unix_binary(browser)))
    });
    found.ok_or_else(|| Error::Browser(format!("could not find {}", browser.name())))
}

/// A browser the dev server launched.
pub(crate) struct Launched {
    pub(crate) process: Child,
    pub(crate) client: CdpClient,
    /// The loaded extension's id, which an Opera that refused the pipe load doesn't give.
    pub(crate) extension_id: Option<String>,
}

/// How the browser is given the extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sideload {
    /// `Extensions.loadUnpacked`, once the browser runs.
    OverPipe,
    /// `--load-extension`, for an Opera without the pipe's load command. Never with the pipe load,
    /// which would load it a second time and leave the first background worker behind, dead.
    BySwitch,
}

/// The browser on its dev profile and debug `port`.
fn command(launch: &Launch<'_>, port: Port, sideload: Sideload, is_theme: bool) -> Result<Command> {
    let Launch {
        browser,
        project,
        profile_directory,
        extension_directory,
        environment,
        ..
    } = *launch;
    let mut command = Command::new(find_binary(browser, environment)?);
    command
        .arg(format!("--user-data-dir={}", profile_directory.display()))
        .arg(format!("--profile-directory={CHROMIUM_PROFILE_NAME}"))
        .arg("--remote-debugging-address=127.0.0.1")
        .arg(format!("--remote-debugging-port={}", port.get()))
        .arg("--no-first-run")
        // The dev browser is always muted
        .arg("--mute-audio")
        .arg("--no-default-browser-check")
        .arg("--disable-blink-features=AutomationControlled")
        .args(language_argument(environment))
        .args(switches::with_defaults(
            browser,
            project.is_edge_sign_in_allowed,
            &project.chromium_args,
        ));
    if is_theme {
        // The profile is seeded from the real one, whose own installed theme the browser would
        // otherwise put back over the developed one moments after each repaint
        command.arg(format!(
            "--disable-extensions-except={}",
            extension_directory.display()
        ));
    }
    let is_opera = browser == Browser::Opera;
    if !is_opera {
        // The browser's own first window would show a new tab from before the extension was
        // loaded; the start page opens the window instead
        command.arg("--no-startup-window");
    }
    let is_sideloaded_by_switch = sideload == Sideload::BySwitch;
    if is_sideloaded_by_switch {
        command.arg(format!(
            "--load-extension={}",
            extension_directory.display()
        ));
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

/// Launches the browser on the start page, or, replacing one, on its `reopened` tabs (the start
/// page when it showed none) without asking for the focus.
pub(crate) async fn launch(launch: Launch<'_>, reopened: Option<&[String]>) -> Result<Launched> {
    let Launch {
        browser,
        project,
        profile_directory,
        extension_directory,
        environment,
        ..
    } = launch;
    profile::chromium::setup(profile_directory, browser, environment).await?;
    let ManifestName { name, theme } = ManifestName::read(extension_directory)?;
    let is_opera = browser == Browser::Opera;
    let is_theme = theme.is_some();
    let port = claim_port(project.port(browser), "debug")?;
    let start_page = std::slice::from_ref(&project.start_url);
    let pages = reopened
        .filter(|tabs| !tabs.is_empty())
        .unwrap_or(start_page);
    let is_replacement = reopened.is_some();
    let browser_command = command(&launch, port, Sideload::OverPipe, is_theme)?;
    let starting = pipe::launch(browser_command, extension_directory, is_replacement).await?;
    log_event(&format!("{} debug port {}", browser.name(), port.get()));
    let client_name = name.clone();
    let client =
        CdpClient::new(port, name, starting.loader.clone()).resuming(project.resume.settings());
    let loaded = PageRefresh::read(extension_directory, project.swap.settings())?;
    // Held from before the load, so the first background worker's requests are held too. A theme
    // runs no script, so there is no load to hold
    let hold = if loaded.is_theme {
        None
    } else {
        Some(client.holding_loads().await?)
    };
    let pipe::Launched {
        mut process,
        outcome,
    } = starting.load(pages).await?;
    match outcome {
        Ok(extension_id) => Ok(Launched {
            process,
            client: match hold {
                Some(hold) => client.supervising_loads(hold, &extension_id, loaded),
                None => client,
            },
            extension_id: Some(extension_id),
        }),
        // Returning drops the hold, which lets everything held go
        Err(error) if is_opera => {
            log_event(&format!(
                "Opera refused the pipe load ({error}) - starting it again with the extension on its command line; pages and the background that start after a swap run the loaded build"
            ));
            process.kill().await?;
            let browser_command = command(&launch, port, Sideload::BySwitch, is_theme)?;
            let starting =
                pipe::launch(browser_command, extension_directory, is_replacement).await?;
            let client = CdpClient::new(port, client_name, starting.loader.clone())
                .resuming(project.resume.settings());
            // The pipe load stays refused, and the switch has the extension loaded already
            let pipe::Launched { process, .. } = starting.load(pages).await?;
            Ok(Launched {
                process,
                client,
                extension_id: None,
            })
        }
        Err(error) => Err(Error::Browser(format!("loading the extension: {error}"))),
    }
}

#[cfg(test)]
mod tests {
    use crate::browser::chromium::*;

    #[test]
    fn versions_compare_by_number_and_other_folders_are_ignored() {
        assert!(version_numbers("100.0.1") > version_numbers("99.9.9"));
        assert_eq!(version_numbers("autoupdate"), None);
    }
}
