//! What the client tells the supervisor, and what it does about each.

use std::sync::Arc;

use tokio::sync::oneshot;

use crate::driver::cdp::supervisor::carry::mirror;
use crate::driver::cdp::supervisor::requests::intercept;
use crate::driver::cdp::supervisor::{carry, extensions_page, reconcile, relay, Shared, Swapped};
use crate::error::{Error, Result};
use crate::extension::content_scripts::ContentScriptEntry;
use crate::extension::pages::hot::ServedScripts;
use crate::extension::refresh::PageRefresh;
use serde_json::Value;

/// What the client tells the supervisor.
#[derive(Debug)]
pub enum Command {
    /// The build swapped in since the extension loaded, or none.
    Swapped(Swapped),
    /// The extension was loaded again with this build.
    Reloaded(Arc<PageRefresh>),
    /// This build is about to be loaded.
    Reloading(Arc<PageRefresh>),
    /// Save what a reload drops, then answer.
    Carry(oneshot::Sender<()>),
    /// Put back what [`Command::Carry`] saved into the reloaded extension, then answer.
    Restore(oneshot::Sender<()>),
    /// What extension pages run ahead of their own scripts.
    PagePrelude(String),
    /// Serve these scripts in place of the hot pages' built entry scripts.
    ServeHot(ServedScripts),
    /// Answer with the content scripts the extension registered at runtime, as last read.
    Registered(oneshot::Sender<Vec<ContentScriptEntry>>),
    /// Evaluate an expression in the background, starting it when it sleeps, and answer with its
    /// value.
    InBackground {
        /// The expression, whose promise is waited on.
        expression: String,
        /// Where the value goes.
        reply: oneshot::Sender<Result<Value>>,
    },
    /// Answer with the statement that inserts again the stylesheet files among these that the
    /// extension inserted.
    Renewal {
        /// The changed files.
        changed: Vec<String>,
        /// Where the statement goes.
        reply: oneshot::Sender<Option<String>>,
    },
    /// Evaluate an expression on the browser's extensions page, and answer with its value.
    OnExtensionsPage {
        /// The expression, whose promise is waited on.
        expression: String,
        /// Where the value goes.
        reply: oneshot::Sender<Result<Value>>,
    },
    /// The dev server stops: take the relayed worlds out, and answer with how many there were.
    Release(oneshot::Sender<usize>),
}

pub(super) fn on_command(shared: &Arc<Shared>, command: Command) {
    match command {
        Command::Swapped(swapped) => {
            let is_on = swapped.is_some();
            let sessions: Vec<String> = {
                let mut state = shared.state();
                state.swapped = swapped;
                // A newer swapped build is read as each script pauses, so only a switch matters
                let is_same_switch = state.is_instrumented == is_on;
                if is_same_switch {
                    return;
                }
                state.is_instrumented = is_on;
                state.documents.keys().cloned().collect()
            };
            for session in sessions {
                shared.instrument(&session, is_on);
            }
        }
        Command::Reloaded(loaded) => {
            {
                let mut state = shared.state();
                state.loaded = Arc::clone(&loaded);
                state.swapped = None;
            }
            tokio::spawn(reconcile::run(
                Arc::clone(shared),
                "the extension reloaded",
                Some(loaded),
            ));
        }
        Command::Reloading(incoming) => {
            let mut state = shared.state();
            if let Some(background) = &incoming.background {
                state.background = Some(background.file.clone());
            }
            // Its background starts before the reload is told as over, and is not a stale one
            state.loaded = incoming;
            state.swapped = None;
        }
        Command::Carry(reply) => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                carry::save(&shared, None).await;
                reply.send(()).ok();
            });
        }
        Command::Restore(reply) => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                carry::restore(&shared).await;
                reply.send(()).ok();
            });
        }
        Command::Registered(reply) => {
            reply.send(shared.state().registered.clone()).ok();
        }
        Command::Release(reply) => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                let _one_at_a_time = shared.reconciling.lock().await;
                reply.send(reconcile::tear_down(&shared).await).ok();
            });
        }
        Command::InBackground { expression, reply } => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                let outcome = relay::in_worker(&shared, &expression).await;
                let value = outcome.and_then(|evaluated| evaluated.map_err(Error::Protocol));
                reply.send(value).ok();
            });
        }
        Command::Renewal { changed, reply } => {
            let renewal = shared.state().mirror.insertions.renewal(&changed);
            let renewal = renewal.unwrap_or_else(|error| {
                tracing::warn!("the inserted stylesheets stay as they were: {error}");
                None
            });
            reply.send(renewal).ok();
        }
        Command::OnExtensionsPage { expression, reply } => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                let value = extensions_page::evaluate(&shared, &expression).await;
                reply.send(value).ok();
            });
        }
        Command::PagePrelude(prelude) => mirror::set_page_prelude(shared, prelude),
        Command::ServeHot(scripts) => {
            shared.state().hot = Some(scripts);
            intercept::enable(shared);
        }
    }
}
