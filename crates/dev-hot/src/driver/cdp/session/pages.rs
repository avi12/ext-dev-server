//! What one target's extension pages are handed after a rebuild: stylesheets swapped in place, a
//! Svelte hot update, or a reload that keeps the scroll position.

use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::{Error as WebSocketError, Message};

use crate::driver::cdp::protocol::{
    EvaluateParams, FrameTree, FrameTreeResult, Incoming, Method, NoParams,
};
use crate::driver::cdp::session::frames::frame_contexts;
use crate::driver::cdp::session::Session;
use crate::driver::net::within;
use crate::error::Result;
use crate::extension::pages::expressions::{
    restore_scroll, HOT_APPLIED, RELOAD, RUNS_HOT_BUNDLE, SCROLL_POSITION,
};
use crate::extension::pages::{PageAction, PagePlan, PageUpdate};

mod panels;

const LOAD_EVENT: &str = "Page.loadEventFired";
const RELOAD_TIMEOUT: Duration = Duration::from_secs(10);

/// What holds an extension page's target.
#[derive(Debug, Clone, Copy)]
pub(in crate::driver::cdp) enum Host<'browser> {
    /// A tab, or a target `Page.reload` serves like one.
    Tab,
    /// A frame that is a target of its own, with the debugger addresses of the open `DevTools`
    /// windows.
    Frame { devtools: &'browser [String] },
}

/// One extension frame of the target and the update it takes.
struct Touched<'plan> {
    frame: String,
    is_main: bool,
    update: &'plan PageUpdate,
}

/// The frames of `tree` that show an extension page `plan` touched, the main frame first.
fn touched_frames<'plan>(
    tree: FrameTree,
    plan: &'plan PagePlan,
    origin: &str,
) -> Vec<Touched<'plan>> {
    let mut pending = vec![(tree, true)];
    let mut found = Vec::new();
    while let Some((
        FrameTree {
            frame,
            child_frames,
        },
        is_main,
    )) = pending.pop()
    {
        let update = frame
            .url
            .strip_prefix(origin)
            .and_then(|path| plan.update_for(path));
        if let Some(update) = update {
            found.push(Touched {
                frame: frame.id,
                is_main,
                update,
            });
        }
        pending.extend(child_frames.into_iter().map(|child| (child, false)));
    }
    found
}

/// The `[x, y]` an evaluation of [`SCROLL_POSITION`] answered.
fn scroll_position(value: Option<&Value>) -> (f64, f64) {
    let coordinate = |index: usize| {
        value
            .and_then(|position| position.get(index))
            .and_then(Value::as_f64)
            .unwrap_or_default()
    };
    (coordinate(0), coordinate(1))
}

impl Session {
    async fn wait_for_event(&mut self, method: &str) -> Result<()> {
        while let Some(frame) = self.socket.next().await {
            let Message::Text(text) = frame? else {
                continue;
            };
            let event: Incoming = serde_json::from_str(text.as_str())?;
            let is_awaited = event.method.as_deref() == Some(method);
            if is_awaited {
                return Ok(());
            }
        }
        Err(WebSocketError::ConnectionClosed.into())
    }

    /// Reloads the target's page and scrolls it back to where it was once it has loaded again.
    /// `Page.reload` serves tabs and the like alone, so a frame that is a target of its own (a
    /// `DevTools` page or panel, a sidebar pane, an extension frame in a web page) reloads itself.
    async fn reload_keeping_scroll(&mut self, host: Host<'_>) -> Result<()> {
        let position = self
            .evaluated(&EvaluateParams::by_value(SCROLL_POSITION))
            .await?;
        let (x, y) = scroll_position(position.value.as_ref());
        self.call(Method::PageEnable, &NoParams {}).await?;
        let is_scrolled = x > 0.0 || y > 0.0;
        if is_scrolled {
            let restore = json!({ "source": restore_scroll(x, y) });
            self.call(Method::PageAddScriptToEvaluateOnNewDocument, &restore)
                .await?;
        }
        match host {
            Host::Frame { devtools } => {
                self.release_panels(devtools).await?;
                self.evaluated(&EvaluateParams::by_value(RELOAD)).await?;
            }
            Host::Tab => {
                self.call(Method::PageReload, &NoParams {}).await?;
            }
        }
        within(
            RELOAD_TIMEOUT,
            "the reloaded page",
            self.wait_for_event(LOAD_EVENT),
        )
        .await
    }

    /// Reloads one frame; tells whether it was the target's own document.
    async fn reload_frame(
        &mut self,
        touched: &Touched<'_>,
        context: u64,
        host: Host<'_>,
    ) -> Result<bool> {
        if touched.is_main {
            self.reload_keeping_scroll(host).await?;
            return Ok(true);
        }
        self.value_in(RELOAD, context).await?;
        Ok(false)
    }

    /// Hands one frame its update; tells whether the target's own document was replaced.
    async fn update_frame(
        &mut self,
        touched: &Touched<'_>,
        context: u64,
        host: Host<'_>,
    ) -> Result<bool> {
        let update = touched.update;
        match &update.action {
            PageAction::Styles => {
                self.value_in(&update.style_expression, context).await?;
                Ok(false)
            }
            PageAction::Hot { expressions } => {
                self.value_in(&update.style_expression, context).await?;
                for expression in expressions {
                    let outcome = self.value_in(expression, context).await?;
                    let is_applied = outcome.as_ref().and_then(Value::as_str) == Some(HOT_APPLIED);
                    if !is_applied {
                        tracing::info!(
                            "{} has no hot boundary for this change - reloading",
                            update.file
                        );
                        return self.reload_frame(touched, context, host).await;
                    }
                }
                Ok(false)
            }
            PageAction::Join => {
                let is_running = self.value_in(RUNS_HOT_BUNDLE, context).await?;
                let is_joined = is_running == Some(Value::Bool(true));
                if is_joined {
                    return Ok(false);
                }
                tracing::info!(
                    "{} opened before its hot bundle - reloading it onto it",
                    update.file
                );
                self.reload_frame(touched, context, host).await
            }
            PageAction::Reload | PageAction::Close => {
                self.reload_frame(touched, context, host).await
            }
        }
    }

    async fn update_frames(
        &mut self,
        plan: &PagePlan,
        origin: &str,
        host: Host<'_>,
    ) -> Result<usize> {
        let tree = self.call(Method::PageGetFrameTree, &NoParams {}).await?;
        let FrameTreeResult { frame_tree } = serde_json::from_value(tree)?;
        let touched = touched_frames(frame_tree, plan, origin);
        if touched.is_empty() {
            return Ok(0);
        }
        self.call(Method::RuntimeEnable, &NoParams {}).await?;
        let mut updated = 0;
        for frame in &touched {
            let Some(contexts) = frame_contexts(&self.contexts, &frame.frame, "", None, false)
            else {
                continue;
            };
            updated += 1;
            if self.update_frame(frame, contexts.page, host).await? {
                break;
            }
        }
        Ok(updated)
    }

    /// Hands the extension pages `plan` touched in the target at `url` their updates; returns how
    /// many frames were handed one.
    pub(in crate::driver::cdp) async fn update_extension_pages(
        url: &str,
        plan: &PagePlan,
        origin: &str,
        host: Host<'_>,
    ) -> Result<usize> {
        let mut session = Self::open(url).await?;
        let outcome = session.update_frames(plan, origin, host).await;
        session.close().await;
        outcome
    }
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::session::pages::*;

    #[test]
    fn a_missing_scroll_position_reads_as_the_top() {
        assert_eq!(scroll_position(None), (0.0, 0.0));
        assert_eq!(scroll_position(Some(&json!([12, 340.5]))), (12.0, 340.5));
    }
}
