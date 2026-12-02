//! Chrome `DevTools` Protocol client: `/json` over plain HTTP on the debug port, one WebSocket per
//! target for the swaps a rebuild makes, and one browser-wide WebSocket that swaps the latest build
//! into whatever starts afterwards. The extension is reloaded by loading it again over the
//! debugging pipe.

mod access;
pub mod bridge;
mod browser_driver;
pub mod protocol;
mod refreshing;
mod restart;
mod session;
pub mod supervisor;
mod worker_hooks;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::{sleep, timeout, Instant};

pub use self::access::endpoint::Endpoint;
use self::access::http;
pub use self::access::loader::{ExtensionLoader, LoadRequest, PipeCommand};
pub use self::access::target::{
    is_extension_target, is_extension_worker, CdpTarget, TargetId, TargetKind,
};
use self::session::Session;
use self::supervisor::Command;
pub use self::supervisor::LoadHold;
use crate::continuity::resume::{RestartSettings, ResumeSettings};
use crate::driver::PAGE_REFRESH_TIMEOUT;
use crate::error::Result;
use crate::extension::refresh::PageRefresh;

const BACKGROUND_START_TIMEOUT: Duration = Duration::from_secs(5);
const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_millis(250);
const CLOSE_PATH: &str = "/json/close/";

/// A CDP client for one browser's debug port, driving the extension of one name.
#[derive(Debug, Clone)]
pub struct CdpClient {
    endpoint: Endpoint,
    extension_name: String,
    loader: ExtensionLoader,
    /// `chrome-extension://<id>/`, once the extension's id is known.
    origin: Option<String>,
    /// The load supervisor, when one runs.
    supervisor: Option<mpsc::UnboundedSender<Command>>,
    /// The downloads the supervisor carries once it runs.
    resume: ResumeSettings,
    /// The jobs started again after a reload.
    restart: RestartSettings,
}

impl CdpClient {
    /// A client for the browser listening on `endpoint`.
    pub fn new(
        endpoint: impl Into<Endpoint>,
        extension_name: String,
        loader: ExtensionLoader,
    ) -> Self {
        Self {
            endpoint: endpoint.into(),
            extension_name,
            loader,
            origin: None,
            supervisor: None,
            resume: ResumeSettings {
                urls: Vec::new(),
                identity: Vec::new(),
                sabr: Vec::new(),
                restart: RestartSettings::OFF,
            },
            restart: RestartSettings::OFF,
        }
    }

    /// The same client, which resumes what `resume` names.
    #[must_use]
    pub fn resuming(mut self, resume: ResumeSettings) -> Self {
        self.restart.clone_from(&resume.restart);
        self.resume = resume;
        self
    }

    /// Holds what the browser starts from now on, for [`Self::supervising_loads`]. Asked before
    /// the extension is loaded, so its first background worker is held like every later one.
    pub async fn holding_loads(&self) -> Result<LoadHold> {
        supervisor::hold(self.endpoint.clone(), self.resume.clone()).await
    }

    /// The same client, with the latest build swapped into every page and background worker of the
    /// extension served from `extension_id` as it starts.
    #[must_use]
    pub fn supervising_loads(
        mut self,
        hold: LoadHold,
        extension_id: &str,
        loaded: PageRefresh,
    ) -> Self {
        let name = &self.extension_name;
        let sender = supervisor::spawn(
            hold,
            extension_id,
            name,
            Arc::new(loaded),
            self.loader.clone(),
        );
        self.supervisor = Some(sender);
        self.origin = Some(supervisor::origin_of(extension_id));
        self
    }

    fn tell(&self, command: Command) {
        if let Some(supervisor) = &self.supervisor {
            supervisor.send(command).ok();
        }
    }

    /// All targets of the browser (`/json/list`).
    pub async fn list_targets(&self) -> Result<Vec<CdpTarget>> {
        let list = http::get(&self.endpoint, "/json/list").await?;
        Ok(serde_json::from_str(&list)?)
    }

    /// The open tabs showing the page `loaded` overrides the new tab with.
    async fn overridden_new_tabs(&self, loaded: &PageRefresh) -> Vec<CdpTarget> {
        if loaded.new_tab_page().is_none() {
            return Vec::new();
        }
        let targets = self.list_targets().await.unwrap_or_default();
        targets.into_iter().filter(CdpTarget::is_new_tab).collect()
    }

    /// Opens the new tab page again in `tabs`, which a reload leaves on the browser's own.
    async fn reopen_new_tabs(&self, tabs: &[CdpTarget]) {
        for tab in tabs {
            let Some(url) = tab.debugger_url() else {
                continue;
            };
            match timeout(PAGE_REFRESH_TIMEOUT, Session::navigate(url, &tab.url)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!("a new tab was not opened again: {error}"),
                Err(_elapsed) => tracing::warn!("a new tab stopped answering"),
            }
        }
    }

    /// What an extension context evaluates to `true` when it is the server's: its origin once
    /// known, which holds across a rebuild that renames the extension, else its name.
    fn ownership_check(&self) -> Result<String> {
        if let Some(origin) = &self.origin {
            let origin = serde_json::to_string(origin.trim_end_matches('/'))?;
            return Ok(format!("globalThis.location?.origin === {origin}"));
        }
        let name = serde_json::to_string(&self.extension_name)?;
        // A browser's own workers can lack `chrome` altogether
        Ok(format!(
            "globalThis.chrome?.runtime?.getManifest?.().name === {name}"
        ))
    }

    /// The extension's own service workers; until its origin is known, every extension's.
    fn is_own_worker(&self, target: &CdpTarget) -> bool {
        is_extension_worker(target) && target.is_at(self.origin.as_deref())
    }

    async fn background_worker_ids(&self) -> Vec<TargetId> {
        let targets = self.list_targets().await.unwrap_or_default();
        targets
            .into_iter()
            .filter(|target| self.is_own_worker(target))
            .map(|target| target.id)
            .collect()
    }

    async fn is_new_worker_started(&self, previous: &[TargetId]) -> bool {
        let deadline = Instant::now() + BACKGROUND_START_TIMEOUT;
        loop {
            let is_out_of_time = Instant::now() >= deadline;
            if is_out_of_time {
                break;
            }
            let ids = self.background_worker_ids().await;
            if ids.iter().any(|id| !previous.contains(id)) {
                return true;
            }
            sleep(BACKGROUND_POLL_INTERVAL).await;
        }
        false
    }

    /// Runs `operation` on every running background worker; tells whether one was the extension's.
    /// A sleeping worker has no target, and the load supervisor hands it the latest build as it
    /// wakes.
    async fn on_workers<F>(&self, operation: impl Fn(String) -> F) -> Result<bool>
    where
        F: Future<Output = Result<bool>>,
    {
        let mut is_reached = false;
        let workers = self.list_targets().await?.into_iter();
        let urls = workers
            .filter(|worker| self.is_own_worker(worker))
            .filter_map(|worker| worker.web_socket_debugger_url);
        for url in urls {
            // One worker that can't be reached never fails the others
            match timeout(PAGE_REFRESH_TIMEOUT, operation(url)).await {
                Ok(Ok(is_ours)) => is_reached |= is_ours,
                Ok(Err(error)) => tracing::warn!("a background worker was skipped: {error}"),
                Err(_elapsed) => tracing::warn!("a background worker stopped answering"),
            }
        }
        Ok(is_reached)
    }
}
