//! A theme's driver: loads each rebuild into the running browser as a theme of its own, checks that
//! it is painted, and relaunches the browser on it when it isn't. An invalid theme leaves the
//! browser as it is.

use std::sync::{Arc, MutexGuard, PoisonError};

use dev_hot::continuity::swap::SwapSettings;
use dev_hot::driver::cdp::CdpClient;
use dev_hot::driver::BrowserDriver;
use dev_hot::extension::content_scripts::ContentScriptEntry;
use dev_hot::extension::pages::hot::ServedScripts;
use dev_hot::extension::pages::PagePlan;
use dev_hot::extension::refresh::{PageRefresh, Script};
use dev_hot::extension::stage::ThemeIdentity;
use dev_hot::Error;
use serde_json::Value;
use tokio::sync::{mpsc, Mutex};

use crate::browser::theme::browser::{Running, ThemeLaunch};
use crate::browser::theme::{manifest, verify};
use crate::error::Result;
use crate::launcher::log_event;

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
    let running = launch.start(launch.stage()?, None, closed.clone()).await?;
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
    /// that one shows the new theme.
    async fn relaunch(&self, running: Running, declarations: &[String]) -> Result<(Running, bool)> {
        let Shared { launch, closed, .. } = &*self.0;
        // The copy goes to a new folder, so it is made while the old browser closes
        let (tabs, staged) = tokio::try_join!(launch.stop(running), async { launch.stage() })?;
        let running = launch.start(staged, Some(&tabs), closed.clone()).await?;
        running.client.clone_into(&mut self.current());
        let is_repainted =
            verify::is_repainted(&running.client, &running.theme, declarations).await;
        Ok((running, is_repainted))
    }

    /// Loads the theme into the running browser, relaunching it when that doesn't repaint it.
    async fn apply(&self) -> dev_hot::Result<()> {
        let Shared { launch, .. } = &*self.0;
        let build = &launch.extension_directory;
        let declarations = manifest::read(build).map_err(Error::Refused)?;
        let mut slot = self.0.running.lock().await;
        let Some(mut running) = slot.take() else {
            return Ok(());
        };
        let staged = match launch.stages.stage(build, ThemeIdentity::Folder) {
            Ok(staged) => staged,
            Err(error) => {
                *slot = Some(running);
                return Err(error.into());
            }
        };
        let loading = running.client.load_theme(&staged).await;
        if let Err(Error::Refused(reason)) = loading {
            launch.stages.discard_all_but(&running.theme);
            *slot = Some(running);
            return Err(Error::Refused(reason));
        }
        if let Ok(theme_id) = loading {
            if verify::is_repainted(&running.client, &staged, &declarations).await {
                running.replace_theme(staged, theme_id).await;
                launch.stages.discard_all_but(&running.theme);
                *slot = Some(running);
                return Ok(());
            }
        }
        log_event("Relaunching the browser to show the new theme");
        match self.relaunch(running, &declarations).await {
            Ok((running, is_repainted)) => {
                launch.stages.discard_all_but(&running.theme);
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

    async fn repaint_theme(&self, _theme: &PageRefresh) -> dev_hot::Result<()> {
        self.apply().await
    }
}
