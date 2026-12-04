//! The installed Firefox on its dev profile: the extension installed as a temporary add-on over
//! its debugger server (RDP). Marionette and the Remote Agent are on by default, so automation tools
//! can attach; both set `navigator.webdriver`, which makes Google refuse sign-in, so they can be
//! left off.

use dev_hot::backoff::Backoff;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use dev_hot::driver::rdp::RdpClient;
use dev_hot::driver::BrowserDriver;
use dev_hot::extension::refresh::{PageRefresh, MANIFEST_FILE};
use dev_hot::types::Port;
use serde::Deserialize;
use tokio::process::{Child, Command};
use tokio::time::Instant;

use crate::browser::startup::{claim_port, CONNECT_RETRY_DELAY, STARTUP_TIMEOUT};
use crate::browser::{language_argument, Browser, Launch};
use crate::error::{Error, Result};
use crate::launcher::log_event;
use crate::profile::{self, Environment};

const PREFERRED_DEBUGGER_PORT: u16 = 6000;
/// Names the port of a Firefox attached to, when it is not the default one.
const DEBUGGER_PORT_VARIABLE: &str = "FIREFOX_DEBUGGER_PORT";
const PREFERRED_REMOTE_AGENT_PORT: u16 = 9230;
/// Where automation tools attach; the next free port when another dev Firefox holds it.
const PREFERRED_MARIONETTE_PORT: u16 = 2829;
/// Lets automation tools reach privileged pages, such as the extension's storage.
const SYSTEM_ACCESS_VARIABLE: &str = "MOZ_REMOTE_ALLOW_SYSTEM_ACCESS";
const MAC_BINARY: &str = "/Applications/Firefox.app/Contents/MacOS/firefox";
const LINUX_BINARY: &str = "firefox";
const WINDOWS_BINARY_PATH: &str = "Mozilla Firefox/firefox.exe";
const PROGRAM_FILES_VARIABLES: [&str; 2] = ["ProgramFiles", "ProgramFiles(x86)"];

/// What the browser shows until the extension is installed.
const BLANK_PAGE: &str = "about:blank";
/// Names an extension whose manifest gives Firefox no id: Firefox makes one up for a temporary
/// add-on, and this stands in for it in the dev server's own folders and prefs.
const UNNAMED_ADDON_ID: &str = "extension@ext-dev-server";

#[derive(Deserialize)]
struct Manifest {
    /// Manifest V2 also takes the older name.
    #[serde(alias = "applications")]
    browser_specific_settings: Option<BrowserSettings>,
}

#[derive(Deserialize)]
struct BrowserSettings {
    gecko: Option<Gecko>,
}

#[derive(Deserialize)]
struct Gecko {
    id: Option<String>,
}

/// The add-on id the built manifest gives Firefox, or a stand-in when it gives none.
pub(crate) fn gecko_id(extension_directory: &Path) -> Result<String> {
    let manifest = std::fs::read_to_string(extension_directory.join(MANIFEST_FILE))?;
    let manifest: Manifest = serde_json::from_str(&manifest)?;
    let id = manifest
        .browser_specific_settings
        .and_then(|settings| settings.gecko)
        .and_then(|gecko| gecko.id);
    Ok(id.unwrap_or_else(|| UNNAMED_ADDON_ID.to_owned()))
}

fn find_firefox(environment: &Environment) -> Result<PathBuf> {
    if cfg!(target_os = "macos") {
        return Ok(PathBuf::from(MAC_BINARY));
    }
    if !cfg!(windows) {
        return Ok(PathBuf::from(LINUX_BINARY));
    }
    PROGRAM_FILES_VARIABLES
        .iter()
        .map(|root| environment.directory(root).join(WINDOWS_BINARY_PATH))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| Error::Browser("could not find Firefox".to_owned()))
}

/// The debugger server opens some time after the process starts.
async fn install_when_ready(
    driver: &RdpClient,
    process: &mut Child,
    loaded: &PageRefresh,
) -> Result<()> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let mut backoff = Backoff::new(CONNECT_RETRY_DELAY);
    loop {
        let Err(error) = driver.reload_extension(loaded).await else {
            return Ok(());
        };
        let is_out_of_time = Instant::now() >= deadline;
        let is_exited = process.try_wait()?.is_some();
        let is_hopeless = is_out_of_time || is_exited;
        if is_hopeless {
            return Err(error.into());
        }
        backoff.wait().await;
    }
}

/// `--attach` on Firefox: installs the build as a temporary add-on in the Firefox already in use,
/// which listens for debuggers on `FIREFOX_DEBUGGER_PORT` (6000 by default).
pub(crate) async fn attach(launch: Launch<'_>) -> Result<RdpClient> {
    let Launch {
        project,
        extension_directory,
        environment,
        loaded,
        ..
    } = launch;
    let port = environment
        .get(DEBUGGER_PORT_VARIABLE)
        .and_then(|value| value.parse().ok())
        .unwrap_or(PREFERRED_DEBUGGER_PORT);
    let driver = RdpClient::new(Port::new(port)?, extension_directory.to_path_buf())
        .resuming(project.resume.settings());
    driver.reload_extension(loaded).await.map_err(|error| {
        Error::Browser(format!(
            "{error} - in about:config set devtools.debugger.remote-enabled to true and \
             devtools.debugger.prompt-connection to false, then start Firefox with \
             -start-debugger-server {port}"
        ))
    })?;
    Ok(driver)
}

pub(crate) async fn launch(
    launch: Launch<'_>,
    is_marionette_enabled: bool,
) -> Result<(Child, RdpClient)> {
    let Launch {
        project,
        profile_directory,
        extension_directory,
        environment,
        loaded,
        ..
    } = launch;
    let gecko_id = gecko_id(extension_directory)?;
    let marionette = claim_port(PREFERRED_MARIONETTE_PORT, "Firefox Marionette")?;
    profile::firefox::setup(profile_directory, environment, &gecko_id, marionette.get()).await?;
    let port = claim_port(PREFERRED_DEBUGGER_PORT, "Firefox debugger")?;
    let mut command = Command::new(find_firefox(environment)?);
    command
        .arg("-profile")
        .arg(profile_directory)
        .args(["-no-remote", "--allow-downgrade", "-start-debugger-server"])
        .arg(port.get().to_string())
        .args(language_argument(environment));
    if cfg!(windows) {
        // Keeps the launched process alive as long as the browser, so its exit means "closed"
        command.arg("-wait-for-browser");
    }
    if is_marionette_enabled {
        let agent = claim_port(PREFERRED_REMOTE_AGENT_PORT, "Firefox Remote Agent")?;
        command
            .arg("--marionette")
            .arg(format!("--remote-debugging-port={}", agent.get()))
            .env(SYSTEM_ACCESS_VARIABLE, "1");
        log_event(&format!("Firefox Remote Agent port {}", agent.get()));
    }
    let mut process = command
        .args(["-url", BLANK_PAGE])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut driver =
        RdpClient::new(port, extension_directory.to_path_buf()).resuming(project.resume.settings());
    if loaded.is_theme {
        let stages = profile::theme_stages(profile_directory, Browser::Firefox)?;
        driver = driver.switching_themes(stages);
    }
    install_when_ready(&driver, &mut process, loaded).await?;
    // Only now, so the page finds the extension: its content scripts, and a new tab it overrides
    if let Err(error) = driver.open_in_first_tab(&project.start_url, loaded).await {
        log_event(&format!("The start page didn't open: {error}"));
    }
    Ok((process, driver))
}
