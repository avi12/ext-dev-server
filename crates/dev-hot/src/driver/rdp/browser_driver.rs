//! What the rebuild loop asks of Firefox.

use std::future::Future;
use std::sync::Arc;

use futures_util::future::join_all;
use serde_json::Value;
use tokio::time::timeout;

use crate::driver::rdp::browser::{caches, icons, manifest, messages, rulesets};
use crate::driver::rdp::documents::addon::{self, any_console, evaluate_in_addon};
use crate::driver::rdp::documents::page_world::matching_tabs;
use crate::driver::rdp::documents::{content_sheets, ran, registered};
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::wire::replies::Tab;
use crate::driver::rdp::{evaluate_awaited, refresh_tab, RdpClient};
use crate::driver::{BrowserDriver, PAGE_REFRESH_TIMEOUT};
use crate::error::Result;
use crate::extension::content_scripts::ContentScriptEntry;
use crate::extension::manifest_change::firefox;
use crate::extension::pages::hot::ServedScripts;
use crate::extension::pages::PagePlan;
use crate::extension::refresh::PageRefresh;

impl BrowserDriver for RdpClient {
    /// The web console reaches the page's own context alone.
    fn is_extension_reachable(&self) -> bool {
        false
    }

    /// The parent process reaches every table and cache the add-on was loaded into.
    fn is_reloadable_in_place(&self) -> bool {
        true
    }

    async fn reload_rulesets(&self, changed: &[String]) -> Result<()> {
        let connection = Connection::open(self.port).await?;
        rulesets::reload(&connection, changed).await
    }

    async fn swap_ran_files(&self, _refresh: &PageRefresh, changed: &[String]) -> Result<usize> {
        let connection = Connection::open(self.port).await?;
        ran::repeat(&connection, changed).await
    }

    async fn write_messages(&self, refresh: &PageRefresh) -> Result<()> {
        let connection = Connection::open(self.port).await?;
        messages::write(&connection, refresh).await
    }

    /// A page that loads after a swap is found by polling instead.
    fn is_load_intercepted(&self) -> bool {
        false
    }

    fn intercept_loads(&self, _swapped: Option<Arc<PageRefresh>>) {}

    /// A reinstall starts every content script in the open tabs.
    fn is_reload_restarting_scripts(&self) -> bool {
        true
    }

    /// A background document, event page or persistent, is ended and started again, which reads
    /// its files anew and leaves the rest of the add-on as it is.
    async fn swap_background(&self, refresh: &PageRefresh) -> Result<bool> {
        self.restart_background(refresh).await
    }

    /// Asks the add-on's background page, which a reinstall would end, or another of its pages
    /// while that one sleeps.
    async fn is_busy(&self, probe: &str) -> Result<bool> {
        let connection = Connection::open(self.port).await?;
        let Some(console) = any_console(&connection).await? else {
            return Ok(false);
        };
        let reply = evaluate_awaited(&connection, &console, probe).await?;
        Ok(reply.is_true())
    }

    async fn apply_manifest(&self, loaded: &Value, built: &PageRefresh) -> Result<bool> {
        let Some(plan) = firefox::plan(loaded, &built.manifest) else {
            return Ok(false);
        };
        // A device's copy is the one its add-on reads
        self.publish_build().await?;
        let connection = Connection::open(self.port).await?;
        let apply = manifest::apply(&connection, &plan);
        if plan.is_restart_needed {
            return self.restart_background_around(built, apply).await;
        }
        apply.await?;
        Ok(true)
    }

    async fn redraw_icon(&self) -> Result<bool> {
        let connection = Connection::open(self.port).await?;
        icons::redraw(&connection).await
    }

    /// Installing an installed temporary add-on again is how Firefox reloads it.
    async fn reload_extension(&self, loaded: &PageRefresh) -> Result<usize> {
        self.write_hot_scripts().await?;
        let directory = self.extension_directory.to_string_lossy();
        let install = async { self.install_temporary_addon(&directory).await.map(drop) };
        self.reinstall(loaded, install).await
    }

    fn publish_build(&self) -> impl Future<Output = Result<()>> + Send {
        self.write_hot_scripts()
    }

    /// Firefox applies a static theme as it installs it.
    async fn repaint_theme(&self, theme: &PageRefresh) -> Result<()> {
        match &self.themes {
            Some(stages) => self.switch_theme(stages).await,
            None => self.reload_extension(theme).await.map(drop),
        }
    }

    async fn refresh_pages(&self, refresh: &PageRefresh) -> Result<usize> {
        let connection = Connection::open(self.port).await?;
        // The old content script copies go before the page's own world is handed the build
        let isolated = self.start_isolated(&connection, refresh).await;
        let tabs = matching_tabs(&connection, refresh).await?;
        let refreshing = tabs.iter().map(|Tab { actor, url }| {
            timeout(
                PAGE_REFRESH_TIMEOUT,
                refresh_tab(&connection, actor, refresh, url),
            )
        });
        let mut reached = 0;
        for outcome in join_all(refreshing).await {
            match outcome {
                Ok(Ok(is_swapped)) => reached += usize::from(is_swapped),
                Ok(Err(error)) => tracing::warn!("RDP refresh of a tab skipped: {error}"),
                Err(_elapsed) => tracing::warn!("a tab stopped answering"),
            }
        }
        if let Some(handover) = isolated {
            match handover.finish(&connection).await {
                // A tab is one page whichever of its worlds took the build
                Ok(frames) => reached = reached.max(frames),
                Err(error) => tracing::warn!("the content scripts were not swapped: {error}"),
            }
        }
        let is_restyled = reached > 0 && !refresh.style_sheets.is_empty();
        if is_restyled {
            if let Err(error) = content_sheets::remove_replaced(&connection).await {
                tracing::warn!("the older stylesheets still apply: {error}");
            }
        }
        Ok(reached)
    }

    /// The add-on's background page, through its own web console; an event page that is
    /// suspended is not reached.
    async fn evaluate_in_background(&self, expression: &str) -> Result<Option<Value>> {
        let connection = Connection::open(self.port).await?;
        evaluate_in_addon(&connection, expression).await
    }

    async fn registered_content_scripts(&self) -> Result<Vec<ContentScriptEntry>> {
        let connection = Connection::open(self.port).await?;
        registered::list(&connection).await
    }

    async fn forget_cached_files(&self, _refresh: &PageRefresh) -> Result<()> {
        let connection = Connection::open(self.port).await?;
        caches::forget_files(&connection).await
    }

    /// Written into the build as it is published, rather than served as a page asks.
    fn serve_hot_scripts(&self, scripts: ServedScripts) -> bool {
        self.hot.set(scripts).is_ok()
    }

    async fn refresh_extension_pages(&self, plan: &PagePlan) -> Result<usize> {
        let connection = Connection::open(self.port).await?;
        addon::refresh_extension_pages(&connection, plan).await
    }
}
