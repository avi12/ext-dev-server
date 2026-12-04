//! Chrome `DevTools` Protocol client: `/json` over plain HTTP on the debug port, one WebSocket per
//! target for the swaps a rebuild makes, and one browser-wide WebSocket that swaps the latest build
//! into whatever starts afterwards. The extension is reloaded by loading it again over the
//! debugging pipe.

mod access;
pub mod bridge;
mod browser_driver;
mod manifest;
pub mod protocol;
mod refreshing;
mod restart;
mod session;
pub mod supervisor;
mod worker_hooks;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{timeout, Instant};

pub use self::access::endpoint::Endpoint;
use self::access::http;
pub use self::access::loader::{ExtensionLoader, LoadRequest, PipeCommand};
pub use self::access::target::{
    is_extension_target, is_extension_worker, CdpTarget, TargetId, TargetKind,
};
use self::session::Session;
use self::supervisor::Command;
pub use self::supervisor::LoadHold;
use crate::backoff::Backoff;
use crate::continuity::resume::{RestartSettings, ResumeSettings};
use crate::driver::{BrowserDriver, PAGE_REFRESH_TIMEOUT};
use crate::error::{Error, Result};
use crate::extension::refresh::{is_same_source, PageRefresh};

const BACKGROUND_START_TIMEOUT: Duration = Duration::from_secs(5);
const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_millis(250);
const CLOSE_PATH: &str = "/json/close/";
/// How long the running extension may take to tell what it was loaded with.
const LOADED_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// What the running extension was loaded with, as [`PageRefresh::loaded_state_expression`] tells.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadedState {
    manifest: Value,
    #[serde(default)]
    stale_messages: Vec<String>,
}

/// What an extension context evaluates to `true` in when it is served from `origin`.
fn origin_check(origin: &str) -> Result<String> {
    let origin = serde_json::to_string(origin.trim_end_matches('/'))?;
    Ok(format!("globalThis.location?.origin === {origin}"))
}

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

    /// Waits for the supervisor to carry out `command`; with none running, nothing is done.
    async fn ask_supervisor(&self, command: fn(oneshot::Sender<()>) -> Command) {
        let (reply, done) = oneshot::channel();
        self.tell(command(reply));
        done.await.ok();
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
        let reopening = tabs.iter().filter_map(|tab| {
            let url = tab.debugger_url()?;
            Some(timeout(
                PAGE_REFRESH_TIMEOUT,
                Session::navigate(url, &tab.url),
            ))
        });
        for outcome in join_all(reopening).await {
            match outcome {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!("a new tab was not opened again: {error}"),
                Err(_elapsed) => tracing::warn!("a new tab stopped answering"),
            }
        }
    }

    /// Whether the browser already runs the manifest, messages and background of `loaded`, the extension
    /// being `extension_id`, so the open tabs can take the build as a swap: a reload cuts every
    /// open tab's content scripts off from the extension, and without `scripting` nothing can link
    /// a tab to it again. Asked of the running background, else of a content script in an open
    /// tab; with neither to ask, or anything that differs, the answer is no. A background asleep
    /// is compared as it starts (`supervisor/starts/stale.rs`).
    pub async fn runs_build(&self, extension_id: &str, loaded: &PageRefresh) -> bool {
        let origin = supervisor::origin_of(extension_id);
        let state = timeout(LOADED_CHECK_TIMEOUT, self.loaded_state(&origin, loaded)).await;
        match state {
            Ok(Ok(Some(state))) => {
                let LoadedState {
                    manifest,
                    stale_messages,
                } = state;
                if !stale_messages.is_empty() {
                    tracing::debug!("the running extension has other messages: {stale_messages:?}");
                }
                stale_messages.is_empty() && loaded.is_loaded_with(&manifest)
            }
            Ok(Ok(None)) | Err(_) => false,
            Ok(Err(error)) => {
                tracing::debug!("the loaded extension could not be read: {error}");
                false
            }
        }
    }

    /// What the extension served from `origin` was loaded with; none when its running background
    /// is not `loaded`'s, or nothing of it answers.
    async fn loaded_state(
        &self,
        origin: &str,
        loaded: &PageRefresh,
    ) -> Result<Option<LoadedState>> {
        let targets = self.list_targets().await?;
        let probe = loaded.loaded_state_expression()?;
        let read = |state: Value| serde_json::from_value::<LoadedState>(state).ok();
        if let Some(background) = &loaded.background {
            let script_url = format!("{origin}{}", background.file);
            let worker = targets.iter().find(|target| {
                target.kind == TargetKind::ServiceWorker && target.url == script_url
            });
            if let Some(url) = worker.and_then(CdpTarget::debugger_url) {
                let ownership = origin_check(origin)?;
                let built: Vec<_> = std::iter::once(background)
                    .chain(&loaded.background_modules)
                    .collect();
                let urls: Vec<String> = built
                    .iter()
                    .map(|script| format!("{origin}{}", script.file))
                    .collect();
                let running = Session::running_background(url, &ownership, &urls, &probe).await?;
                let current = running.filter(|running| {
                    let mut pairs = built.iter().zip(&running.sources);
                    pairs.all(|(built, running)| is_same_source(&built.source, running))
                });
                return Ok(current.and_then(|running| read(running.state)));
            }
        }
        // Every matching tab is asked at once, and the first to answer settles it
        let mut asking: FuturesUnordered<_> = targets
            .iter()
            .filter(|target| target.kind.is_frame_host() && loaded.is_matching(&target.url))
            .filter_map(CdpTarget::debugger_url)
            .map(|url| self.state_told_by(url, origin, &probe))
            .collect();
        while let Some(told) = asking.next().await {
            match told {
                Ok(Some(state)) => return Ok(read(state)),
                Ok(None) => {}
                Err(error) => tracing::debug!("an open tab did not tell its manifest: {error}"),
            }
        }
        Ok(None)
    }

    /// What the tab at `url` tells of the extension served from `origin`, through its content
    /// script's world.
    async fn state_told_by(&self, url: &str, origin: &str, probe: &str) -> Result<Option<Value>> {
        let mut session = Session::open(url).await?;
        let state = session
            .loaded_state(&self.extension_name, origin, probe)
            .await;
        session.close().await;
        state
    }

    /// Hands the open tabs `loaded` as a swap, and whatever starts from now on, in a browser that
    /// runs its manifest and background but may hold earlier content scripts; returns how many
    /// pages were handed it. A frame whose scripts only an earlier run's relayed world could take
    /// is left to be relayed afresh, and not counted.
    pub async fn swap_into_loaded(&self, loaded: &PageRefresh) -> Result<usize> {
        self.intercept_loads(Some(Arc::new(loaded.clone())));
        self.refresh_open_pages(loaded, true).await
    }

    /// What an extension context evaluates to `true` when it is the server's: its origin once
    /// known, which holds across a rebuild that renames the extension, else its name.
    fn ownership_check(&self) -> Result<String> {
        if let Some(origin) = &self.origin {
            return origin_check(origin);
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
        let mut backoff = Backoff::new(BACKGROUND_POLL_INTERVAL);
        loop {
            let is_out_of_time = Instant::now() >= deadline;
            if is_out_of_time {
                return false;
            }
            let ids = self.background_worker_ids().await;
            if ids.iter().any(|id| !previous.contains(id)) {
                return true;
            }
            backoff.wait().await;
        }
    }

    /// Runs `operation` on every running background worker; tells whether one was the extension's.
    /// A sleeping worker has no target, and the load supervisor hands it the latest build as it
    /// wakes. When none was the extension's and one failed, the failure is returned.
    async fn on_workers<F>(&self, operation: impl Fn(String) -> F) -> Result<bool>
    where
        F: Future<Output = Result<bool>>,
    {
        let mut is_reached = false;
        let workers = self.list_targets().await?.into_iter();
        let urls = workers
            .filter(|worker| self.is_own_worker(worker))
            .filter_map(|worker| worker.web_socket_debugger_url);
        let outcomes =
            join_all(urls.map(|url| timeout(PAGE_REFRESH_TIMEOUT, operation(url)))).await;
        let mut failure = None;
        for outcome in outcomes {
            // One worker that can't be reached never fails the others
            match outcome {
                Ok(Ok(is_ours)) => is_reached |= is_ours,
                Ok(Err(error)) => failure = Some(error),
                Err(_elapsed) => failure = Some(Error::Timeout("a background worker's answer")),
            }
        }
        match failure {
            Some(error) if !is_reached => Err(error),
            Some(error) => {
                tracing::warn!("a background worker was skipped: {error}");
                Ok(true)
            }
            None => Ok(is_reached),
        }
    }
}
