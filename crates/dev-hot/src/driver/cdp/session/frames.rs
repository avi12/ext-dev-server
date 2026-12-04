//! A page's frames and the extension's worlds in each, and shutting one of those worlds down.

use serde_json::Value;

use crate::driver::cdp::protocol::{
    relayed_world_name, ExecutionContext, Frame, FrameTree, FrameTreeResult, Method, NoParams,
    RELAYED_WORLD_PREFIX,
};
use crate::driver::cdp::session::{Session, LINKED_CHECK};
use crate::error::Result;
use crate::extension::refresh::PageRefresh;

const ABOUT_SCHEME: &str = "about:";
/// True in a user script world, which the debugger names and places like a content script's: it
/// reaches the extension, yet has none of a content script's APIs.
const USER_SCRIPT_WORLD_CHECK: &str = "Boolean(globalThis.chrome?.runtime?.id) \
     && typeof globalThis.chrome.runtime.getManifest !== 'function'";

/// The kind of world a content script copy is stopped in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::driver::cdp) enum WorldKind {
    /// The page's own, shared with the page: only the copy's own cleanups run.
    Page,
    /// An isolated world that still reaches the extension.
    Linked,
    /// An isolated world a reload cut off from the extension.
    CutOff,
}

/// One frame of a page and the contexts in it.
#[derive(Debug, Clone)]
pub(in crate::driver::cdp) struct FrameWorlds {
    pub(in crate::driver::cdp) frame_id: String,
    pub(in crate::driver::cdp) url: String,
    /// The nearest ancestor's URL that is no `about:` one.
    pub(in crate::driver::cdp) parent_url: Option<String>,
    pub(in crate::driver::cdp) is_top: bool,
    /// The page's own context.
    pub(in crate::driver::cdp) page: Option<u64>,
    /// The extension's isolated contexts, each with whether it still reaches the extension.
    pub(in crate::driver::cdp) extension: Vec<(u64, bool)>,
    /// Those of `extension` that are relayed worlds, the server's or an earlier run's.
    pub(in crate::driver::cdp) relayed: Vec<u64>,
    /// Relayed worlds a dev server made for another extension.
    pub(in crate::driver::cdp) foreign_relays: Vec<u64>,
}

/// The frames of `tree`, top first, each with the URL it inherits.
fn flatten(tree: FrameTree) -> Vec<FrameWorlds> {
    let mut pending = vec![(tree, None::<String>, true)];
    let mut frames = Vec::new();
    while let Some((
        FrameTree {
            frame,
            child_frames,
        },
        parent_url,
        is_top,
    )) = pending.pop()
    {
        let inherited = if frame.url.starts_with(ABOUT_SCHEME) {
            parent_url.clone()
        } else {
            Some(frame.url.clone())
        };
        for child in child_frames {
            pending.push((child, inherited.clone(), false));
        }
        frames.push(FrameWorlds {
            frame_id: frame.id,
            url: frame.url,
            parent_url,
            is_top,
            page: None,
            extension: Vec::new(),
            relayed: Vec::new(),
            foreign_relays: Vec::new(),
        });
    }
    frames
}

impl Session {
    /// Every frame of the target and the contexts in it.
    pub(in crate::driver::cdp) async fn frame_worlds(
        &mut self,
        extension_name: &str,
        origin: &str,
    ) -> Result<Vec<FrameWorlds>> {
        let result = self.call(Method::PageGetFrameTree, &NoParams {}).await?;
        let FrameTreeResult { frame_tree } = serde_json::from_value(result)?;
        let mut frames = flatten(frame_tree);
        self.call(Method::RuntimeEnable, &NoParams {}).await?;
        let contexts = std::mem::take(&mut self.contexts);
        let relayed_name = relayed_world_name(origin);
        for frame in &mut frames {
            let of_frame = contexts.iter().filter(|context| {
                context.aux_data.frame_id.as_deref() == Some(frame.frame_id.as_str())
            });
            for context in of_frame {
                if context.aux_data.is_default {
                    frame.page = Some(context.id);
                } else if context.is_content_script_of(extension_name, Some(origin)) {
                    // No answer: the context is gone, so there is no world to bring in line
                    let Some(is_linked) = self.value_in(LINKED_CHECK, context.id).await? else {
                        continue;
                    };
                    let is_user_world = is_linked == Value::Bool(true)
                        && self.is_user_script_world(context.id).await?;
                    if is_user_world {
                        continue;
                    }
                    frame
                        .extension
                        .push((context.id, is_linked == Value::Bool(true)));
                    let is_relayed = context.name == relayed_name;
                    if is_relayed {
                        frame.relayed.push(context.id);
                    }
                } else if context.name.starts_with(RELAYED_WORLD_PREFIX) {
                    frame.foreign_relays.push(context.id);
                }
            }
        }
        Ok(frames)
    }

    async fn is_user_script_world(&mut self, context_id: u64) -> Result<bool> {
        let answer = self.value_in(USER_SCRIPT_WORLD_CHECK, context_id).await?;
        Ok(answer == Some(Value::Bool(true)))
    }

    /// Drops the user script worlds from the contexts reported so far, so none is taken for a
    /// content script's.
    pub(super) async fn forget_user_script_worlds(
        &mut self,
        extension_name: &str,
        origin: Option<&str>,
    ) -> Result<()> {
        let own: Vec<u64> = self
            .contexts
            .iter()
            .filter(|context| context.is_content_script_of(extension_name, origin))
            .map(|context| context.id)
            .collect();
        for context_id in own {
            if self.is_user_script_world(context_id).await? {
                self.contexts.retain(|context| context.id != context_id);
            }
        }
        Ok(())
    }

    /// What `probe` answers in one of the browser's own isolated worlds of the target that still
    /// reaches the extension. A relayed world is left out: it answers for the build that relayed
    /// it, not the one the browser loaded.
    pub(in crate::driver::cdp) async fn loaded_state(
        &mut self,
        extension_name: &str,
        origin: &str,
        probe: &str,
    ) -> Result<Option<Value>> {
        self.call(Method::RuntimeEnable, &NoParams {}).await?;
        let relayed = relayed_world_name(origin);
        let own: Vec<u64> = self
            .contexts
            .iter()
            .filter(|context| {
                context.is_content_script_of(extension_name, Some(origin))
                    && context.name != relayed
            })
            .map(|context| context.id)
            .collect();
        for context_id in own {
            let state = self.value_in(probe, context_id).await?;
            if let Some(state) = state.filter(Value::is_object) {
                return Ok(Some(state));
            }
        }
        Ok(None)
    }

    /// Stops the content scripts running in one context: each is told a newer copy started (how
    /// WXT retires a copy: it runs the script's own `onInvalidated` cleanups), then whatever it left
    /// listening in an isolated world is removed.
    pub(in crate::driver::cdp) async fn shut_down_world(
        &mut self,
        context_id: u64,
        stop_expressions: &[String],
        world: WorldKind,
    ) -> Result<()> {
        for expression in stop_expressions {
            self.value_in(expression, context_id).await?;
        }
        match world {
            WorldKind::Page => self.release_page_world(context_id).await,
            WorldKind::Linked => self.release_world(context_id, true).await,
            WorldKind::CutOff => self.release_world(context_id, false).await,
        }
    }

    /// The value of `expression` in one context; nothing when it threw or the context is gone.
    pub(in crate::driver::cdp) async fn value_of(
        &mut self,
        expression: &str,
        context_id: u64,
    ) -> Result<Option<Value>> {
        self.value_in(expression, context_id).await
    }

    /// Whether the document whose own context is `context_id` is still loading.
    pub(in crate::driver::cdp) async fn is_loading(&mut self, context_id: u64) -> Result<bool> {
        let state = self.value_in("document.readyState", context_id).await?;
        Ok(state
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|state| state != "complete"))
    }

    /// Runs `expression` in one context; a thrown exception is logged.
    pub(in crate::driver::cdp) async fn run_in(
        &mut self,
        context_id: u64,
        expression: &str,
    ) -> Result<()> {
        self.value_in(expression, context_id).await.map(|_value| ())
    }
}

/// The frames in `tree` whose document the content scripts run on, and whether each is the tab's
/// top frame (the tree's root, when `is_top_target`).
pub(in crate::driver::cdp::session) fn matching_frames(
    tree: FrameTree,
    refresh: &PageRefresh,
    is_top_target: bool,
) -> Vec<(Frame, bool)> {
    let mut pending = vec![(tree, is_top_target)];
    let mut frames = Vec::new();
    while let Some((
        FrameTree {
            frame,
            child_frames,
        },
        is_top,
    )) = pending.pop()
    {
        pending.extend(child_frames.into_iter().map(|child| (child, false)));
        if refresh.is_matching(&frame.url) {
            frames.push((frame, is_top));
        }
    }
    frames
}

/// One frame's contexts: its own, and this extension's content scripts' when there is one.
pub(in crate::driver::cdp::session) struct FrameContexts {
    pub(in crate::driver::cdp::session) page: u64,
    pub(in crate::driver::cdp::session) isolated: Option<u64>,
}

/// The contexts of `frame`; a relayed world is left out with `is_relay_skipped`.
pub(in crate::driver::cdp::session) fn frame_contexts(
    contexts: &[ExecutionContext],
    frame: &str,
    extension_name: &str,
    origin: Option<&str>,
    is_relay_skipped: bool,
) -> Option<FrameContexts> {
    let relayed_name = origin.map(relayed_world_name);
    let of_frame = || {
        contexts
            .iter()
            .filter(|context| context.aux_data.frame_id.as_deref() == Some(frame))
    };
    let page = of_frame().find(|context| context.aux_data.is_default)?.id;
    // A context created later is listed beside an orphaned one, and is the one to use
    let isolated = of_frame()
        .filter(|context| context.is_content_script_of(extension_name, origin))
        .filter(|context| {
            !is_relay_skipped || relayed_name.as_deref() != Some(context.name.as_str())
        })
        .map(|context| context.id)
        .max();
    Some(FrameContexts { page, isolated })
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::protocol::Frame;
    use crate::driver::cdp::session::frames::*;

    fn frame(id: &str, url: &str, child_frames: Vec<FrameTree>) -> FrameTree {
        FrameTree {
            frame: Frame {
                id: id.to_owned(),
                url: url.to_owned(),
            },
            child_frames,
        }
    }

    #[test]
    fn about_frames_inherit_the_nearest_real_url() {
        let blank = frame(
            "blank",
            "about:blank",
            vec![frame("inner", "about:srcdoc", Vec::new())],
        );
        let tree = frame("top", "https://a.b/", vec![blank]);
        let frames = flatten(tree);
        let parent_of = |id: &str| {
            frames
                .iter()
                .find(|frame| frame.frame_id == id)
                .and_then(|frame| frame.parent_url.clone())
        };
        assert_eq!(parent_of("blank").as_deref(), Some("https://a.b/"));
        assert_eq!(parent_of("inner").as_deref(), Some("https://a.b/"));
        assert!(frames
            .first()
            .is_some_and(|top| top.is_top && top.parent_url.is_none()));
    }
}
