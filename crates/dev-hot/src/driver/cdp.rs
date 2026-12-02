//! Chrome `DevTools` Protocol client: `/json` over plain HTTP on the debug port, one WebSocket per
//! target for the swaps a rebuild makes, and one browser-wide WebSocket that swaps the latest build
//! into whatever starts afterwards. The extension is reloaded by loading it again over the
//! debugging pipe.

pub mod bridge;
mod endpoint;
mod http;
mod loader;
pub mod protocol;
mod refreshing;
mod restart;
mod session;
pub mod supervisor;
mod target;
mod worker_hooks;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout, Instant};

pub use self::endpoint::Endpoint;
pub use self::loader::{ExtensionLoader, LoadRequest, PipeCommand};
use self::refreshing::{forget_cached_files, refresh_target, update_extension_target};
use self::session::handover::Handover;
use self::session::Session;
use self::supervisor::Command;
pub use self::supervisor::LoadHold;
pub use self::target::{is_extension_target, is_extension_worker, CdpTarget, TargetId, TargetKind};
use crate::content_scripts::ContentScriptEntry;
use crate::driver::{BrowserDriver, PAGE_REFRESH_TIMEOUT};
use crate::error::{Error, Result};
use crate::pages::hot::ServedScripts;
use crate::pages::{PageAction, PagePlan};
use crate::refresh::{PageRefresh, Script};
use crate::resume::{RestartSettings, ResumeSettings};
use crate::swap::SwapSettings;

const BACKGROUND_START_TIMEOUT: Duration = Duration::from_secs(5);
const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_millis(250);
const BACKGROUND_START_ATTEMPTS: u32 = 3;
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

impl BrowserDriver for CdpClient {
    fn is_extension_reachable(&self) -> bool {
        true
    }

    fn is_load_intercepted(&self) -> bool {
        self.supervisor.is_some()
    }

    /// The open documents are left with the copies they had.
    fn is_reload_restarting_scripts(&self) -> bool {
        false
    }

    fn intercept_loads(&self, swapped: Option<Arc<PageRefresh>>) {
        self.tell(Command::Swapped(swapped));
    }

    async fn swap_background(&self, background: &Script, swap: &SwapSettings) -> Result<bool> {
        let ownership = &self.ownership_check()?;
        let is_installed_fired = !swap.is_installed_event_skipped;
        self.on_workers(|url| async move {
            Session::swap_background(&url, background, ownership, is_installed_fired).await
        })
        .await
    }

    /// The background holds the jobs' state, so it is asked first. Once the extension's origin is
    /// known, a copy of the same extension the profile installed itself is never asked.
    async fn is_busy(&self, probe: &str) -> Result<bool> {
        let is_ours = |target: &CdpTarget| match &self.origin {
            Some(origin) => target.url.starts_with(origin.as_str()),
            None => is_extension_target(target),
        };
        let mut targets: Vec<CdpTarget> = self
            .list_targets()
            .await?
            .into_iter()
            .filter(is_ours)
            .collect();
        targets.sort_by_key(|target| !is_extension_worker(target));
        let ownership = self.ownership_check()?;
        let mut failure = None;
        for url in targets.iter().filter_map(CdpTarget::debugger_url) {
            let asking = Session::probe(url, &ownership, probe);
            match timeout(PAGE_REFRESH_TIMEOUT, asking).await {
                Ok(Ok(Some(is_busy))) => return Ok(is_busy),
                Ok(Ok(None)) => {}
                Ok(Err(error)) => failure = Some(error),
                Err(_elapsed) => failure = Some(Error::Timeout("a busy probe's answer")),
            }
        }
        // Another context may have answered for a failed one; with none, nobody knows
        failure.map_or(Ok(false), Err)
    }

    fn built_in_job_check(&self) -> Option<&'static str> {
        Some(worker_hooks::BUILT_IN_JOB_CHECK)
    }

    async fn offscreen_documents(&self) -> Result<Vec<String>> {
        let Some(origin) = &self.origin else {
            return Ok(Vec::new());
        };
        let targets = self.list_targets().await?;
        let documents = targets
            .iter()
            .filter(|target| target.kind == TargetKind::BackgroundPage)
            .filter_map(|target| target.url.strip_prefix(origin.as_str()))
            .filter_map(|path| path.split(['?', '#']).next())
            .map(str::to_owned);
        Ok(documents.collect())
    }

    async fn redraw_icon(&self) -> Result<bool> {
        let ownership = &self.ownership_check()?;
        self.on_workers(|url| async move { Session::redraw_icon(&url, ownership).await })
            .await
    }

    /// A reload that lands while the previous reload's service worker is still registering fails
    /// that registration and leaves the extension with no background at all, so each reload waits
    /// for a fresh worker and retries without one.
    async fn reload_extension(&self, loaded: &PageRefresh) -> Result<usize> {
        let new_tabs = self.overridden_new_tabs(loaded).await;
        let jobs = self.save_jobs().await;
        // Told first: the new worker attaches before the reload is over, maybe under a new name
        let incoming = Arc::new(loaded.clone());
        self.tell(Command::Reloading(Arc::clone(&incoming)));
        for i_attempt in 1..=BACKGROUND_START_ATTEMPTS {
            let previous = self.background_worker_ids().await;
            self.loader.load().await?;
            if self.is_new_worker_started(&previous).await {
                // The open tabs are cut off from the reloaded extension until they are relinked
                self.tell(Command::Reloaded(incoming));
                self.reopen_new_tabs(&new_tabs).await;
                self.restart_jobs(jobs).await;
                return Ok(0);
            }
            tracing::info!(
                "The extension's background didn't start (attempt {i_attempt}/{BACKGROUND_START_ATTEMPTS})"
            );
        }
        Ok(0)
    }

    /// Loading a theme again has Chromium build its theme pack afresh from the new files; a theme
    /// has no background to wait for.
    async fn repaint_theme(&self, _theme: &PageRefresh) -> Result<()> {
        self.loader.load().await
    }

    async fn refresh_pages(&self, refresh: &PageRefresh) -> Result<usize> {
        let pages = self
            .list_targets()
            .await?
            .into_iter()
            .filter(|target| target.kind.is_frame_host() && refresh.is_matching(&target.url));
        let handover = Handover {
            refresh,
            origin: self.origin.as_deref(),
            is_top_target: false,
        };
        let refreshing = pages.map(|target| refresh_target(target, handover, &self.extension_name));
        let outcomes = join_all(refreshing).await;
        Ok(outcomes.into_iter().filter(|reached| *reached).count())
    }

    /// In the pages that can reach the extension's files: its own and those its scripts run on.
    async fn forget_cached_files(&self, refresh: &PageRefresh) -> Result<()> {
        let origin = self.origin.as_deref();
        let pages = self.list_targets().await?.into_iter().filter(|target| {
            let is_extension_url = origin.is_some_and(|origin| target.url.starts_with(origin));
            target.kind.is_frame_host() && (is_extension_url || refresh.is_matching(&target.url))
        });
        join_all(pages.map(forget_cached_files)).await;
        Ok(())
    }

    fn serve_hot_scripts(&self, scripts: ServedScripts) -> bool {
        self.tell(Command::ServeHot(scripts));
        self.supervisor.is_some()
    }

    /// Pages the extension keeps alive are closed by target, since a script may not close a tab it
    /// did not open.
    /// Through the load supervisor, which starts a sleeping background; with none, nothing is
    /// reached.
    async fn evaluate_in_background(&self, expression: &str) -> Result<Option<Value>> {
        if self.supervisor.is_none() {
            return Ok(None);
        }
        let (reply, value) = oneshot::channel();
        self.tell(Command::InBackground {
            expression: expression.to_owned(),
            reply,
        });
        match value.await {
            Ok(value) => value.map(Some),
            Err(_closed) => Ok(None),
        }
    }

    /// As the load supervisor last read them: on start, after each change of host access and
    /// each call of the extension's that changes them.
    async fn registered_content_scripts(&self) -> Result<Vec<ContentScriptEntry>> {
        if self.supervisor.is_none() {
            return Ok(Vec::new());
        }
        let (reply, registered) = oneshot::channel();
        self.tell(Command::Registered(reply));
        Ok(registered.await.unwrap_or_default())
    }

    async fn refresh_extension_pages(&self, plan: &PagePlan) -> Result<usize> {
        let Some(origin) = &self.origin else {
            return Ok(0);
        };
        let pages = self.list_targets().await?.into_iter().filter(|target| {
            let is_extension_url = target.url.starts_with(origin.as_str());
            target.kind != TargetKind::ServiceWorker && (is_extension_url || target.is_new_tab())
        });
        let mut updated = 0;
        for target in pages {
            let path = target.url.get(origin.len()..).unwrap_or_default();
            let is_closed = plan
                .update_for(path)
                .is_some_and(|update| update.action == PageAction::Close);
            if is_closed {
                http::get(&self.endpoint, &format!("{CLOSE_PATH}{}", target.id)).await?;
                updated += 1;
                continue;
            }
            updated += update_extension_target(&target, plan, origin).await;
        }
        Ok(updated)
    }
}
