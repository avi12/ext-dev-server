//! How a project wants its scripts swapped, for extensions that clean up after themselves in
//! different ways or not at all. The project's `devserver.toml` is read into this by the dev tool;
//! every field's default is the plain swap.

use serde::Deserialize;

/// When the copy already running is released, relative to the new copy starting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SwapOrder {
    /// The old copy is released, then the new one runs.
    #[default]
    OldFirst,
    /// The new copy runs, then the old one is released, so what the old copy put on the page stays
    /// until the new one has replaced it.
    NewFirst,
}

/// Where a replayed event is fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReplayTarget {
    /// The frame's `window`.
    Window,
    /// The frame's `document`.
    Document,
}

impl ReplayTarget {
    /// The global naming the target in a page's script.
    pub const fn global(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Document => "document",
        }
    }
}

/// An event a script waits for that already fired in an open page, fired again once a new copy of
/// the script runs there.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayEvent {
    /// The built script, as the manifest names it.
    pub script: String,
    /// Where the event is fired.
    pub target: ReplayTarget,
    /// The event's type.
    #[serde(rename = "type")]
    pub kind: String,
}

/// What is applied to the running extension rather than taken in by a reload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InPlace {
    /// Rebuilt `_locales`.
    pub should_apply_locales: bool,
    /// Rebuilt static rulesets, as session rules.
    pub should_apply_rulesets: bool,
    /// Whether the loaded folder is the user's own, which nothing is written into.
    pub is_build_read_only: bool,
}

/// How the project's scripts are swapped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwapSettings {
    /// Whether the page's own world keeps a ledger of what each copy of the extension's scripts
    /// leaves running there, so an old copy can be released without its own cleanup code.
    pub is_main_world_tracked: bool,
    /// When the old copy is released.
    pub order: SwapOrder,
    /// Events fired again for a new copy.
    pub replay_events: Vec<ReplayEvent>,
    /// Elements an old copy leaves on the page, removed before the new copy runs.
    pub cleanup_selectors: Vec<String>,
    /// Scripts that can't run twice in one document: a page running one is reloaded instead.
    pub reload_tabs_for: Vec<String>,
    /// Scripts that run again in every open page after the background is swapped.
    pub rerun_after_background_swap: Vec<String>,
    /// Whether the swapped background skips the `onInstalled` a reload would have fired.
    pub is_installed_event_skipped: bool,
    /// Scripts the extension injects into the page's own world itself, swapped into the pages that
    /// run them.
    pub injected_scripts: Vec<String>,
    /// Globals of the page's own world restored when the copy that overwrote them is released, as
    /// dotted paths from the global object.
    pub restored_globals: Vec<String>,
    /// What the browser reads only as it loads the extension, applied to the running one all the
    /// same.
    pub in_place: InPlace,
}

impl SwapSettings {
    /// Whether the page's own world keeps a ledger: asked for, or needed to tell which pages run an
    /// injected script.
    pub const fn is_ledger_kept(&self) -> bool {
        self.is_main_world_tracked || !self.injected_scripts.is_empty()
    }

    /// Whether a page running `file` is reloaded instead of swapped.
    pub fn is_reloaded_for(&self, file: &str) -> bool {
        self.reload_tabs_for.iter().any(|reloaded| reloaded == file)
    }

    /// The events replayed for a new copy of `file`.
    pub fn replays_of<'settings>(
        &'settings self,
        file: &'settings str,
    ) -> impl Iterator<Item = &'settings ReplayEvent> + 'settings {
        self.replay_events
            .iter()
            .filter(move |event| event.script == file)
    }
}

#[cfg(test)]
mod tests {
    use crate::continuity::swap::*;

    #[test]
    fn the_default_is_the_plain_swap() {
        let settings = SwapSettings::default();
        assert_eq!(settings.order, SwapOrder::OldFirst);
        assert!(!settings.is_ledger_kept());
        assert!(!settings.is_installed_event_skipped);
    }

    #[test]
    fn injected_scripts_need_the_ledger() {
        let settings = SwapSettings {
            injected_scripts: vec!["page.js".to_owned()],
            ..SwapSettings::default()
        };
        assert!(settings.is_ledger_kept());
    }

    #[test]
    fn replays_and_reloads_are_per_script() {
        let replay = |script: &str| ReplayEvent {
            script: script.to_owned(),
            target: ReplayTarget::Document,
            kind: "ready".to_owned(),
        };
        let settings = SwapSettings {
            replay_events: vec![replay("a.js"), replay("b.js"), replay("a.js")],
            reload_tabs_for: vec!["c.js".to_owned()],
            ..SwapSettings::default()
        };
        assert_eq!(settings.replays_of("a.js").count(), 2);
        assert_eq!(settings.replays_of("c.js").count(), 0);
        assert!(settings.is_reloaded_for("c.js"));
        assert!(!settings.is_reloaded_for("a.js"));
    }
}
