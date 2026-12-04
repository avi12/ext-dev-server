//! How the dev server talks to the running browser: the Chrome `DevTools` Protocol for Chromium,
//! Firefox's remote debugging protocol (RDP) for Firefox. The extension needs no dev-only
//! permission or code.

pub mod cdp;
mod ledger;
pub(crate) mod net;
pub mod rdp;

use std::future::{ready, Future};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::error::Result;
use crate::extension::content_scripts::ContentScriptEntry;
use crate::extension::pages::hot::ServedScripts;
use crate::extension::pages::PagePlan;
use crate::extension::refresh::PageRefresh;

/// A page that stops answering can't hold up the refresh of the others.
const PAGE_REFRESH_TIMEOUT: Duration = Duration::from_secs(10);

/// Operations on a running browser.
pub trait BrowserDriver: Send + Sync {
    /// Whether the extension's background can be evaluated into, rather than only started again.
    fn is_extension_reachable(&self) -> bool;

    /// Whether everything that starts gets the latest swapped build, so nothing has to look for
    /// newly loaded pages.
    fn is_load_intercepted(&self) -> bool;

    /// Whether reloading the extension starts its content scripts again in the documents already
    /// open, where a never-swapped script would then run twice.
    fn is_reload_restarting_scripts(&self) -> bool;

    /// Hands every page and background worker that starts from now on this build in place of the
    /// one the extension was loaded with, or lets them run the loaded one again.
    fn intercept_loads(&self, swapped: Option<Arc<PageRefresh>>);

    /// Brings the running background up to `refresh`'s: swapped into its service worker, or,
    /// where there is none, its document ended and started again. Tells whether one was running.
    fn swap_background(&self, refresh: &PageRefresh) -> impl Future<Output = Result<bool>> + Send;

    /// Whether the extension runs a long job right now, as `probe` (from
    /// [`crate::continuity::jobs::JobSettings::probe`]) answers in its background, or in one of its pages
    /// while the background sleeps; `false` when the extension has no context to ask, and an error
    /// when asking failed.
    fn is_busy(&self, probe: &str) -> impl Future<Output = Result<bool>> + Send;

    /// Statements that return `true` from the busy probe while the extension runs a job the browser
    /// itself can tell of, whatever the project names; none where the driver knows of none.
    fn built_in_job_check(&self) -> Option<&'static str> {
        None
    }

    /// The files of the open offscreen documents, held with the jobs' pages while a job runs.
    fn offscreen_documents(&self) -> impl Future<Output = Result<Vec<String>>> + Send {
        ready(Ok(Vec::new()))
    }

    /// Draws the rebuilt icons on the toolbar; tells whether the background was running to do it.
    fn redraw_icon(&self) -> impl Future<Output = Result<bool>> + Send;

    /// Hands the running extension what the build `built` changed of the manifest `loaded` it
    /// runs with. False when part of it takes a reload.
    fn apply_manifest(
        &self,
        _loaded: &Value,
        _built: &PageRefresh,
    ) -> impl Future<Output = Result<bool>> + Send {
        ready(Ok(false))
    }

    /// Loads the freshly built extension into the browser, which then runs `loaded`, and links the
    /// open tabs to it again; returns how many open pages the load itself started the scripts in.
    fn reload_extension(&self, loaded: &PageRefresh) -> impl Future<Output = Result<usize>> + Send;

    /// Puts a swapped build's files where the browser reads the extension from, before anything is
    /// handed them; nothing to do where that is the build output itself.
    fn publish_build(&self) -> impl Future<Output = Result<()>> + Send {
        ready(Ok(()))
    }

    /// Evaluates the rebuilt scripts into every open page the content scripts run on that has not
    /// had them yet, without reloading it; returns how many pages were handed them.
    fn refresh_pages(&self, refresh: &PageRefresh) -> impl Future<Output = Result<usize>> + Send;

    /// Has the open documents, and the scripts started from now on, read the extension's files off
    /// disk again, which they would otherwise get from caches; nothing to do where none are kept.
    fn forget_cached_files(
        &self,
        _refresh: &PageRefresh,
    ) -> impl Future<Output = Result<()>> + Send {
        ready(Ok(()))
    }

    /// Puts the rebuilt theme on the browser's frame, which repaints without a restart or a tab
    /// closing.
    fn repaint_theme(&self, theme: &PageRefresh) -> impl Future<Output = Result<()>> + Send;
    /// Serves the hot pages' bundles in place of their built entry scripts as each extension page
    /// loads; tells whether this browser can.
    fn serve_hot_scripts(&self, scripts: ServedScripts) -> bool;

    /// Hands every open extension page its part of `plan`; returns how many were handed one.
    fn refresh_extension_pages(
        &self,
        plan: &PagePlan,
    ) -> impl Future<Output = Result<usize>> + Send;

    /// Evaluates `expression` in the extension's background, starting it first where the browser
    /// can, and waits on its promise; the value, or `None` when no background was reached.
    fn evaluate_in_background(
        &self,
        _expression: &str,
    ) -> impl Future<Output = Result<Option<Value>>> + Send {
        ready(Ok(None))
    }

    /// Whether the running browser can be made to read anything the extension was loaded with
    /// again: its files ([`Self::forget_cached_files`]), messages ([`Self::write_messages`]) and
    /// static rulesets ([`Self::reload_rulesets`]). Then only a manifest change needs a reload.
    fn is_reloadable_in_place(&self) -> bool {
        false
    }

    /// Has the browser take in the static ruleset files among `changed`.
    fn reload_rulesets(&self, _changed: &[String]) -> impl Future<Output = Result<()>> + Send {
        ready(Ok(()))
    }

    /// Has the browser answer every context of the extension with the messages of `refresh`.
    fn write_messages(&self, _refresh: &PageRefresh) -> impl Future<Output = Result<()>> + Send {
        ready(Ok(()))
    }

    /// Has extension pages, the open ones and those opened from now on, run `prelude` ahead of
    /// their own scripts; an empty one stops that.
    fn set_page_prelude(&self, _prelude: &str) {}

    /// Takes out what the dev server put in the browser that would not work without it, before it
    /// stops; returns how many content script worlds that was.
    fn release(&self) -> impl Future<Output = usize> + Send {
        ready(0)
    }

    /// The files the extension's user scripts (`userScripts.register`) are made of; none where
    /// the driver can't swap them.
    fn user_script_files(&self) -> impl Future<Output = Result<Vec<String>>> + Send {
        ready(Ok(Vec::new()))
    }

    /// Brings the open documents that hold the old copy of one of `changed` up to date: user
    /// scripts (whose files the browser is had to take anew) and scripts the extension runs on
    /// request run again, stylesheet files it inserted are inserted again. Returns how many pages
    /// those were.
    fn swap_ran_files(
        &self,
        _refresh: &PageRefresh,
        _changed: &[String],
    ) -> impl Future<Output = Result<usize>> + Send {
        ready(Ok(0))
    }

    /// The content scripts the extension registered at runtime (`scripting.registerContentScripts`),
    /// as the browser last reported them; none where the background can't be read.
    fn registered_content_scripts(
        &self,
    ) -> impl Future<Output = Result<Vec<ContentScriptEntry>>> + Send {
        ready(Ok(Vec::new()))
    }
}
