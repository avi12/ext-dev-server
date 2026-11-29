//! A theme's driver: loads each rebuild into the running browser, checks that it repainted, and
//! relaunches the browser on the new theme when it didn't. An invalid theme leaves the browser as
//! it is.

use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::SystemTime;

use dev_hot::content_scripts::ContentScriptEntry;
use dev_hot::driver::cdp::CdpClient;
use dev_hot::driver::BrowserDriver;
use dev_hot::pages::hot::ServedScripts;
use dev_hot::pages::PagePlan;
use dev_hot::refresh::{PageRefresh, Script};
use dev_hot::swap::SwapSettings;
use dev_hot::Error;
use serde_json::Value;
use tokio::sync::{mpsc, Mutex};

use crate::error::Result;
use crate::launcher::log_event;
use crate::theme::browser::{Running, ThemeLaunch};
use crate::theme::{manifest, verify};

struct Shared {
    launch: ThemeLaunch,
    /// None only once a relaunch failed, which ends the session.
    running: Mutex<Option<Running>>,
    /// The current browser's client, for the calls that can't wait.
    client: std::sync::Mutex<CdpClient>,
    closed: mpsc::Sender<()>,
}

/// Drives the theme's browser, whichever process that currently is.
#[derive(Clone)]
pub(crate) struct ThemeDriver(Arc<Shared>);

/// Launches the theme's browser; the receiver hears when it closes on its own or can't be
/// relaunched.
pub(crate) async fn launch(launch: ThemeLaunch) -> Result<(ThemeDriver, mpsc::Receiver<()>)> {
    let (closed, closing) = mpsc::channel(1);
    let running = launch.start(None, closed.clone()).await?;
    let shared = Shared {
        launch,
        client: std::sync::Mutex::new(running.client.clone()),
        running: Mutex::new(Some(running)),
        closed,
    };
    Ok((ThemeDriver(Arc::new(shared)), closing))
}

impl ThemeDriver {
    fn current(&self) -> MutexGuard<'_, CdpClient> {
        self.0.client.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn client(&self) -> CdpClient {
        self.current().clone()
    }

    /// Replaces `running` with a new browser, which loads the theme as it starts; tells whether
    /// that one shows the new theme, built `since` this rebuild: a pack the old browser already
    /// built from it is not written again.
    async fn relaunch(
        &self,
        running: Running,
        declarations: &[String],
        since: SystemTime,
    ) -> Result<(Running, bool)> {
        let Shared { launch, closed, .. } = &*self.0;
        let tabs = launch.stop(running).await?;
        let running = launch.start(Some(&tabs), closed.clone()).await?;
        running.client.clone_into(&mut self.current());
        let directory = &launch.extension_directory;
        let is_repainted =
            verify::is_repainted(&running.client, directory, declarations, since).await;
        Ok((running, is_repainted))
    }

    /// Loads the theme into the running browser, relaunching it when that doesn't repaint it.
    async fn apply(&self, theme: &PageRefresh) -> dev_hot::Result<()> {
        let directory = &self.0.launch.extension_directory;
        let declarations = manifest::read(directory).map_err(Error::Refused)?;
        let mut slot = self.0.running.lock().await;
        let Some(running) = slot.take() else {
            return Ok(());
        };
        let since = SystemTime::now();
        let loading = running.client.repaint_theme(theme).await;
        if let Err(Error::Refused(reason)) = loading {
            *slot = Some(running);
            return Err(Error::Refused(reason));
        }
        if let Some(native) = &running.native {
            native.repaint();
        }
        let is_repainted = loading.is_ok()
            && verify::is_repainted(&running.client, directory, &declarations, since).await;
        if is_repainted {
            // The theme is in place either way, so a missed picture is no reason to relaunch
            if let Err(error) = running.client.refresh_theme_pictures().await {
                log_event(&format!(
                    "Open new tab pages keep the previous background picture: {error}"
                ));
            }
            *slot = Some(running);
            return Ok(());
        }
        log_event("Relaunching the browser to show the new theme");
        match self.relaunch(running, &declarations, since).await {
            Ok((running, is_repainted)) => {
                // The browser stays up either way, so the next edit can still repaint it
                *slot = Some(running);
                if is_repainted {
                    return Ok(());
                }
                Err(Error::Protocol(
                    "the relaunched browser doesn't show the new theme's colors".to_owned(),
                ))
            }
            Err(error) => {
                self.0.closed.try_send(()).ok();
                Err(Error::Protocol(format!("relaunching the browser: {error}")))
            }
        }
    }
}

impl BrowserDriver for ThemeDriver {
    fn is_extension_reachable(&self) -> bool {
        self.client().is_extension_reachable()
    }

    fn is_load_intercepted(&self) -> bool {
        self.client().is_load_intercepted()
    }

    fn is_reload_restarting_scripts(&self) -> bool {
        self.client().is_reload_restarting_scripts()
    }

    fn intercept_loads(&self, swapped: Option<Arc<PageRefresh>>) {
        self.client().intercept_loads(swapped);
    }

    async fn swap_background(
        &self,
        background: &Script,
        settings: &SwapSettings,
    ) -> dev_hot::Result<bool> {
        self.client().swap_background(background, settings).await
    }

    async fn is_busy(&self, probe: &str) -> dev_hot::Result<bool> {
        self.client().is_busy(probe).await
    }

    async fn redraw_icon(&self) -> dev_hot::Result<bool> {
        self.client().redraw_icon().await
    }

    async fn reload_extension(&self, loaded: &PageRefresh) -> dev_hot::Result<usize> {
        self.client().reload_extension(loaded).await
    }

    async fn publish_build(&self) -> dev_hot::Result<()> {
        self.client().publish_build().await
    }

    async fn refresh_pages(&self, refresh: &PageRefresh) -> dev_hot::Result<usize> {
        self.client().refresh_pages(refresh).await
    }

    fn serve_hot_scripts(&self, scripts: ServedScripts) -> bool {
        self.client().serve_hot_scripts(scripts)
    }

    async fn refresh_extension_pages(&self, plan: &PagePlan) -> dev_hot::Result<usize> {
        self.client().refresh_extension_pages(plan).await
    }

    async fn evaluate_in_background(&self, expression: &str) -> dev_hot::Result<Option<Value>> {
        self.client().evaluate_in_background(expression).await
    }

    async fn registered_content_scripts(&self) -> dev_hot::Result<Vec<ContentScriptEntry>> {
        self.client().registered_content_scripts().await
    }

    async fn repaint_theme(&self, theme: &PageRefresh) -> dev_hot::Result<()> {
        self.apply(theme).await
    }
}
