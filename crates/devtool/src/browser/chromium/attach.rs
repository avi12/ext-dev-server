//! `--attach` on Chrome, Edge or Opera: the browser already in use, with the build loaded unpacked
//! by hand. Nothing of it is launched, cloned, muted or closed.

use std::path::{Path, PathBuf};

use dev_hot::driver::cdp::bridge::Bridge;
use dev_hot::driver::cdp::CdpClient;

use crate::browser::chromium::ManifestName;
use crate::browser::{Browser, Launch};
use crate::error::{Error, Result};
use crate::launcher::log_event;
use crate::profile::{self, Environment};

/// Names the running browser's user data folder, when it is not the default one.
const USER_DATA_VARIABLE_SUFFIX: &str = "_USER_DATA_DIR";
/// What a browser taking debugging connections writes there: its port, then its socket's path.
const ACTIVE_PORT_FILE: &str = "DevToolsActivePort";

fn how_to_allow(browser: Browser) -> String {
    let scheme = match browser {
        Browser::Edge => "edge",
        Browser::Opera => "opera",
        Browser::Chrome | Browser::Firefox | Browser::FirefoxAndroid => "chrome",
    };
    format!(
        "open {scheme}://inspect/#remote-debugging in your {} and allow remote debugging",
        browser.name()
    )
}

fn user_data_directory(browser: Browser, environment: &Environment) -> PathBuf {
    let variable = format!(
        "{}{USER_DATA_VARIABLE_SUFFIX}",
        browser.slug().to_uppercase()
    );
    environment.get(&variable).map_or_else(
        || profile::chromium::user_data_directory(browser, environment),
        PathBuf::from,
    )
}

/// The browser's own WebSocket, as its active port file names it.
fn socket_url(active_port: &str) -> Option<String> {
    let mut lines = active_port.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    Some(format!("ws://127.0.0.1:{port}{path}"))
}

async fn connect(browser: Browser, user_data: &Path) -> Result<Bridge> {
    let unreachable = |reason: String| {
        Error::Browser(format!(
            "it takes no debugging connection ({reason}) - {}",
            how_to_allow(browser)
        ))
    };
    let file = user_data.join(ACTIVE_PORT_FILE);
    let url = std::fs::read_to_string(&file)
        .ok()
        .and_then(|active_port| socket_url(&active_port))
        .ok_or_else(|| unreachable(format!("no {}", file.display())))?;
    log_event(&format!(
        "Connecting to your {} - allow the connection if it asks",
        browser.name()
    ));
    Bridge::open(&url)
        .await
        .map_err(|error| unreachable(error.to_string()))
}

/// Connects to the running browser and takes over the extension loaded from the build folder,
/// waiting for it to be loaded there. The bridge lasts as long as the session.
pub(crate) async fn attach(launch: Launch<'_>) -> Result<(Bridge, CdpClient)> {
    let Launch {
        browser,
        project,
        extension_directory,
        environment,
        loaded,
        ..
    } = launch;
    let bridge = connect(browser, &user_data_directory(browser, environment)).await?;
    let folder = extension_directory.display();
    let id = bridge
        .unpacked_extension(extension_directory, || {
            log_event(&format!(
                "Load unpacked this folder on the extensions page (developer mode on): {folder}"
            ));
        })
        .await?;
    let ManifestName { name, .. } = ManifestName::read(extension_directory)?;
    let loader = bridge.loader(&id);
    let client =
        CdpClient::new(bridge.endpoint(), name, loader.clone()).resuming(project.resume.settings());
    let hold = client.holding_loads().await?;
    // The browser may still run what it loaded before this build. A reload would cut the open
    // tabs' content scripts off, so it happens only for a manifest or background that differs,
    // before supervision starts, which then brings the open tabs in line
    let is_build_loaded = client.runs_build(&id, loaded).await;
    if !is_build_loaded {
        loader.load().await?;
    }
    let client = client.supervising_loads(hold, &id, loaded.clone());
    if is_build_loaded {
        let pages = client.swap_into_loaded(loaded).await?;
        log_event(&format!(
            "{} runs this build's manifest - swapped {pages} open page(s) instead of reloading",
            browser.name()
        ));
    }
    Ok((bridge, client))
}

#[cfg(test)]
mod tests {
    use crate::browser::chromium::attach::*;

    #[test]
    fn the_socket_is_read_from_the_active_port_file() {
        assert_eq!(
            socket_url("9222\n/devtools/browser/abc\n").as_deref(),
            Some("ws://127.0.0.1:9222/devtools/browser/abc")
        );
        assert_eq!(socket_url("9222"), None);
    }
}
