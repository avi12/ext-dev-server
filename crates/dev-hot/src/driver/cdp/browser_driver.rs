//! What the rebuild loop asks of a Chromium browser, carried out over CDP.

use crate::driver::cdp::access::http;
use crate::driver::cdp::access::target::{
    is_extension_target, is_extension_worker, CdpTarget, TargetKind,
};
use crate::driver::cdp::refreshing::{
    forget_cached_files, refresh_target, update_extension_target,
};
use crate::driver::cdp::session::handover::Handover;
use crate::driver::cdp::session::Session;
use crate::driver::cdp::supervisor::Command;
use crate::driver::cdp::{worker_hooks, CdpClient, CLOSE_PATH};
use crate::driver::{BrowserDriver, PAGE_REFRESH_TIMEOUT};
use crate::error::{Error, Result};
use crate::extension::content_scripts::ContentScriptEntry;
use crate::extension::pages::hot::ServedScripts;
use crate::extension::pages::is_stylesheet;
use crate::extension::pages::{PageAction, PagePlan};
use crate::extension::refresh::PageRefresh;
use futures_util::future::join_all;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::timeout;

const BACKGROUND_START_ATTEMPTS: u32 = 3;
/// How long taking the relayed worlds out may hold up the dev server's stop.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(10);

/// How the address of a `DevTools` window starts.
const DEVTOOLS_PREFIX: &str = "devtools://";

impl CdpClient {
    /// Hands `refresh` to every open page the content scripts run on; returns how many took it.
    /// `is_relay_unserved` as [`Handover`] tells.
    pub(super) async fn refresh_open_pages(
        &self,
        refresh: &PageRefresh,
        is_relay_unserved: bool,
    ) -> Result<usize> {
        let pages = self
            .list_targets()
            .await?
            .into_iter()
            .filter(|target| target.kind.is_frame_host() && refresh.is_matching(&target.url));
        let handover = Handover {
            refresh,
            origin: self.origin.as_deref(),
            is_top_target: false,
            is_relay_unserved,
        };
        let refreshing = pages.map(|target| refresh_target(target, handover, &self.extension_name));
        let outcomes = join_all(refreshing).await;
        Ok(outcomes.into_iter().filter(|reached| *reached).count())
    }
}

impl CdpClient {
    /// Inserts again the stylesheet files among `changed` that the extension inserted; returns how
    /// many documents that was.
    async fn renew_inserted_sheets(&self, changed: Vec<String>) -> Result<usize> {
        if changed.is_empty() {
            return Ok(0);
        }
        let (reply, renewal) = oneshot::channel();
        self.tell(Command::Renewal { changed, reply });
        let Ok(Some(renewal)) = renewal.await else {
            return Ok(0);
        };
        let renewed = self.evaluate_in_background(&renewal).await?;
        Ok(renewed
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default())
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

    async fn swap_background(&self, refresh: &PageRefresh) -> Result<bool> {
        let Some(background) = refresh.background_for_swap().await? else {
            return Ok(false);
        };
        let background = &background;
        let ownership = &self.ownership_check()?;
        let is_installed_fired = !refresh.swap.is_installed_event_skipped;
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
        let ownership = &ownership;
        // Asked together, answers kept in the worker-first order
        let answers = join_all(
            targets
                .iter()
                .filter_map(CdpTarget::debugger_url)
                .map(|url| timeout(PAGE_REFRESH_TIMEOUT, Session::probe(url, ownership, probe))),
        )
        .await;
        let mut failure = None;
        for answer in answers {
            match answer {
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

    async fn apply_manifest(&self, loaded: &Value, built: &PageRefresh) -> Result<bool> {
        self.apply_manifest_change(loaded, &built.manifest).await
    }

    async fn redraw_icon(&self) -> Result<bool> {
        let ownership = &self.ownership_check()?;
        let redrawn = self
            .on_workers(|url| async move { Session::redraw_icon(&url, ownership).await })
            .await;
        // A background that failed to draw is not asleep
        Ok(redrawn.unwrap_or_else(|error| {
            tracing::warn!("the toolbar icon was not redrawn: {error}");
            true
        }))
    }

    /// A reload that lands while the previous reload's service worker is still registering fails
    /// that registration and leaves the extension with no background at all, so each reload waits
    /// for a fresh worker and retries without one.
    async fn reload_extension(&self, loaded: &PageRefresh) -> Result<usize> {
        let new_tabs = self.overridden_new_tabs(loaded).await;
        let jobs = self.save_jobs().await;
        self.ask_supervisor(Command::Carry).await;
        // Told first: the new worker attaches before the reload is over, maybe under a new name
        let incoming = Arc::new(loaded.clone());
        self.tell(Command::Reloading(Arc::clone(&incoming)));
        for i_attempt in 1..=BACKGROUND_START_ATTEMPTS {
            let previous = self.background_worker_ids().await;
            self.loader.load().await?;
            // An extension with no background has no worker to wait for
            let is_up = loaded.background.is_none() || self.is_new_worker_started(&previous).await;
            if is_up {
                // The open tabs are cut off from the reloaded extension until they are relinked
                self.tell(Command::Reloaded(incoming));
                self.reopen_new_tabs(&new_tabs).await;
                // The state first, which the jobs may rely on
                self.ask_supervisor(Command::Restore).await;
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
        self.refresh_open_pages(refresh, false).await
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

    fn set_page_prelude(&self, prelude: &str) {
        self.tell(Command::PagePrelude(prelude.to_owned()));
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

    async fn user_script_files(&self) -> Result<Vec<String>> {
        self.read_user_script_files().await
    }

    async fn swap_ran_files(&self, refresh: &PageRefresh, changed: &[String]) -> Result<usize> {
        let (sheets, scripts): (Vec<String>, Vec<String>) = changed
            .iter()
            .cloned()
            .partition(|file| is_stylesheet(file));
        let renewed = self.renew_inserted_sheets(sheets).await?;
        if scripts.is_empty() {
            return Ok(renewed);
        }
        Ok(renewed + self.swap_ran_copies(refresh, &scripts).await?)
    }

    async fn release(&self) -> usize {
        if self.supervisor.is_none() {
            return 0;
        }
        let (reply, released) = oneshot::channel();
        self.tell(Command::Release(reply));
        timeout(RELEASE_TIMEOUT, released)
            .await
            .ok()
            .and_then(std::result::Result::ok)
            .unwrap_or_default()
    }

    async fn refresh_extension_pages(&self, plan: &PagePlan) -> Result<usize> {
        let Some(origin) = &self.origin else {
            return Ok(0);
        };
        let targets = self.list_targets().await?;
        let devtools: Vec<String> = targets
            .iter()
            .filter(|target| target.url.starts_with(DEVTOOLS_PREFIX))
            .filter_map(|target| target.debugger_url().map(str::to_owned))
            .collect();
        let devtools = devtools.as_slice();
        let pages = targets.into_iter().filter(|target| {
            let is_extension_url = target.url.starts_with(origin.as_str());
            target.kind != TargetKind::ServiceWorker && (is_extension_url || target.is_new_tab())
        });
        // Each page is its own target, so one page's reload never waits on another's load
        let refreshes = pages.map(|target| async move {
            let path = target.url.get(origin.len()..).unwrap_or_default();
            let is_closed = plan
                .update_for(path)
                .is_some_and(|update| update.action == PageAction::Close);
            if !is_closed {
                return Ok(update_extension_target(&target, plan, origin, devtools).await);
            }
            http::get(&self.endpoint, &format!("{CLOSE_PATH}{}", target.id)).await?;
            Ok::<usize, Error>(1)
        });
        let mut updated = 0;
        for outcome in join_all(refreshes).await {
            updated += outcome?;
        }
        Ok(updated)
    }
}
