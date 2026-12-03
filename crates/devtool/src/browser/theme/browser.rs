//! The Chromium browser a theme is developed in: launched by this server, and replaced by a new one
//! when it can't be made to repaint. Only the process launched here is ever closed.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use dev_hot::driver::cdp::CdpClient;
use dev_hot::extension::refresh::PageRefresh;
use dev_hot::extension::stage::{Stages, ThemeIdentity};
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::browser::{chromium, Browser, Launch};
use crate::error::Result;
use crate::profile::{self, Environment};
use crate::project::Project;

/// How long a browser asked to close may take before its process is ended.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// What every launch of this session's browser needs.
pub(crate) struct ThemeLaunch {
    pub(crate) browser: Browser,
    pub(crate) project: Project,
    pub(crate) profile_directory: PathBuf,
    pub(crate) extension_directory: PathBuf,
    pub(crate) environment: Arc<Environment>,
    pub(crate) loaded: PageRefresh,
    pub(crate) stages: Stages,
}

/// One launched browser, and the task that waits on its process.
pub(super) struct Running {
    pub(super) client: CdpClient,
    /// The theme copy this browser shows: its folder and its extension id.
    pub(super) theme: PathBuf,
    pub(super) theme_id: Option<String>,
    /// Told to end the process, after which its exit is no longer the session's end.
    stop: oneshot::Sender<()>,
    watcher: JoinHandle<()>,
}

impl Running {
    /// Notes the copy now shown and uninstalls the one it replaced, which the browser otherwise
    /// keeps, disabled, until it next starts.
    pub(super) async fn replace_theme(&mut self, theme: PathBuf, theme_id: String) {
        self.theme = theme;
        let Some(replaced) = self.theme_id.replace(theme_id) else {
            return;
        };
        if let Err(error) = self.client.uninstall_theme(&replaced).await {
            tracing::debug!("the replaced theme stays installed for now: {error}");
        }
    }
}

/// Reports the browser closing on its own; once told to stop it, waits for it to exit instead.
async fn watch(mut process: Child, stop: oneshot::Receiver<()>, closed: mpsc::Sender<()>) {
    tokio::select! {
        biased;
        Ok(()) = stop => {
            if timeout(CLOSE_TIMEOUT, process.wait()).await.is_err() {
                process.kill().await.ok();
            }
        }
        _status = process.wait() => {
            closed.send(()).await.ok();
        }
    }
}

impl ThemeLaunch {
    /// A fresh copy of the theme, in a folder no earlier load used.
    pub(super) fn stage(&self) -> Result<PathBuf> {
        Ok(self
            .stages
            .stage(&self.extension_directory, ThemeIdentity::Folder)?)
    }

    /// Launches the browser on `staged`, a fresh copy of the theme.
    pub(super) async fn start(
        &self,
        staged: PathBuf,
        reopened: Option<&[String]>,
        closed: mpsc::Sender<()>,
    ) -> Result<Running> {
        let launch = Launch {
            browser: self.browser,
            project: &self.project,
            profile_directory: &self.profile_directory,
            extension_directory: &staged,
            environment: &self.environment,
            loaded: &self.loaded,
        };
        let chromium::Launched {
            process,
            client,
            extension_id,
        } = chromium::launch(launch, reopened).await?;
        let (stop, stopped) = oneshot::channel();
        let watcher = tokio::spawn(watch(process, stopped, closed));
        Ok(Running {
            client,
            theme: staged,
            theme_id: extension_id,
            stop,
            watcher,
        })
    }

    /// Closes `running` and releases the profile; returns the tabs it showed.
    pub(super) async fn stop(&self, running: Running) -> Result<Vec<String>> {
        // A browser that no longer answers is replaced by one on the start page
        let tabs = running
            .client
            .open_tab_addresses()
            .await
            .unwrap_or_default();
        running.stop.send(()).ok();
        if let Err(error) = running.client.close_browser().await {
            tracing::debug!("the browser was not asked to close: {error}");
        }
        running.watcher.await.ok();
        profile::stop_leftover_instances(&self.profile_directory).await?;
        Ok(tabs)
    }
}
