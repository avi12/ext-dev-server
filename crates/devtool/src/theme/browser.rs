//! The Chromium browser a theme is developed in: launched by this server, and replaced by a new one
//! when it can't be made to repaint. Only the process launched here is ever closed.

use std::path::PathBuf;
use std::time::Duration;

use dev_hot::driver::cdp::CdpClient;
use dev_hot::refresh::PageRefresh;
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::browser::{chromium, Browser, Launch};
use crate::error::Result;
use crate::profile::{self, Environment};
use crate::project::{Project, ThemeRepaint};
use crate::theme::{start_native_repaint, verify, NativeRepaint};

/// How long a browser asked to close may take before its process is ended.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// What every launch of this session's browser needs.
pub(crate) struct ThemeLaunch {
    pub(crate) browser: Browser,
    pub(crate) project: Project,
    pub(crate) profile_directory: PathBuf,
    pub(crate) extension_directory: PathBuf,
    pub(crate) environment: Environment,
    pub(crate) loaded: PageRefresh,
}

/// One launched browser, and the task that waits on its process.
pub(super) struct Running {
    pub(super) client: CdpClient,
    pub(super) native: Option<NativeRepaint>,
    /// Told to end the process, after which its exit is no longer the session's end.
    stop: oneshot::Sender<()>,
    watcher: JoinHandle<()>,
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
    pub(super) async fn start(
        &self,
        reopened: Option<&[String]>,
        closed: mpsc::Sender<()>,
    ) -> Result<Running> {
        let launch = Launch {
            browser: self.browser,
            project: &self.project,
            profile_directory: &self.profile_directory,
            extension_directory: &self.extension_directory,
            environment: &self.environment,
            loaded: &self.loaded,
        };
        verify::discard_pack(&self.extension_directory)?;
        let (process, client) = chromium::launch(launch, reopened).await?;
        let native = match process.id() {
            Some(pid) if self.project.theme.repaint == ThemeRepaint::Native => {
                start_native_repaint(pid, &self.profile_directory).await
            }
            _ => None,
        };
        let (stop, stopped) = oneshot::channel();
        let watcher = tokio::spawn(watch(process, stopped, closed));
        Ok(Running {
            client,
            native,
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
