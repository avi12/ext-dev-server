//! `[swap]`: how the scripts are swapped, for extensions with no cleanup code of their own.

use std::sync::Arc;

use dev_hot::continuity::swap::{InPlace, ReplayEvent, SwapOrder, SwapSettings};
use serde::Deserialize;

/// The globals extensions commonly wrap, restored when the copy that wrapped them is released.
const DEFAULT_RESTORED_GLOBALS: [&str; 5] = [
    "fetch",
    "XMLHttpRequest.prototype.open",
    "XMLHttpRequest.prototype.send",
    "history.pushState",
    "history.replaceState",
];

/// What the browser reads only as it loads the extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoadedOnce {
    /// `_locales`: `chrome.i18n.getMessage`, `__MSG_` in stylesheets and the button and sidebar
    /// titles answer from the build, while the name and description the browser shows of the
    /// extension itself wait for a reload.
    Locales,
    /// Static `declarativeNetRequest` rulesets: the extension's background disables each changed
    /// one and adds its rules as session rules.
    Rulesets,
}

/// How the scripts are swapped. Every default is the plain swap, for extensions that retire their
/// own old copies (as WXT's content script context does).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct SwapConfig {
    /// Whether the page's own world keeps a ledger of what each copy of the extension's scripts
    /// leaves running there (listeners, observers, timers, channels, overwritten globals), so an
    /// old copy is released with no cleanup code of its own.
    #[serde(rename = "track-main-world")]
    pub should_track_main_world: bool,
    /// `old-first` releases the old copy before the new one runs; `new-first` runs the new copy,
    /// then releases the old one.
    pub order: SwapOrder,
    /// Events a script waits for that already fired, fired again at the new copy's listeners.
    pub replay_events: Vec<ReplayEvent>,
    /// Elements an old copy leaves on the page, removed before the new copy runs.
    pub cleanup_selectors: Vec<String>,
    /// Content scripts that can't run twice in one document: when one is rebuilt, the extension is
    /// reloaded and then the tabs running it.
    pub reload_tabs_for: Vec<String>,
    /// Content scripts that run again in every open page after the background is swapped.
    pub rerun_after_background_swap: Vec<String>,
    /// Whether the swapped background gets the `onInstalled` (`reason: "update"`) a reload fires.
    #[serde(rename = "fire-installed-event")]
    pub should_fire_installed_event: bool,
    /// Scripts the extension injects into the page's own world itself (`scripting.executeScript`),
    /// swapped into the pages that run them; they need the ledger, which they turn on.
    pub injected_scripts: Vec<String>,
    /// Globals of the page's own world restored when the copy that overwrote them is released.
    pub restore_globals: Vec<String>,
    /// What the browser reads only as it loads the extension, applied to the running one all the
    /// same instead of reloading it. Both by default; an empty list reloads for both.
    pub apply_without_reload: Vec<LoadedOnce>,
}

impl Default for SwapConfig {
    fn default() -> Self {
        Self {
            should_track_main_world: false,
            order: SwapOrder::OldFirst,
            replay_events: Vec::new(),
            cleanup_selectors: Vec::new(),
            reload_tabs_for: Vec::new(),
            rerun_after_background_swap: Vec::new(),
            should_fire_installed_event: true,
            injected_scripts: Vec::new(),
            restore_globals: DEFAULT_RESTORED_GLOBALS.map(str::to_owned).to_vec(),
            apply_without_reload: vec![LoadedOnce::Locales, LoadedOnce::Rulesets],
        }
    }
}

impl SwapConfig {
    /// The settings the hot loop swaps with.
    pub fn settings(&self) -> Arc<SwapSettings> {
        Arc::new(SwapSettings {
            is_main_world_tracked: self.should_track_main_world,
            order: self.order,
            replay_events: self.replay_events.clone(),
            cleanup_selectors: self.cleanup_selectors.clone(),
            reload_tabs_for: self.reload_tabs_for.clone(),
            rerun_after_background_swap: self.rerun_after_background_swap.clone(),
            is_installed_event_skipped: !self.should_fire_installed_event,
            injected_scripts: self.injected_scripts.clone(),
            restored_globals: self.restore_globals.clone(),
            in_place: InPlace {
                should_apply_locales: self.apply_without_reload.contains(&LoadedOnce::Locales),
                should_apply_rulesets: self.apply_without_reload.contains(&LoadedOnce::Rulesets),
                is_build_read_only: false,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::error::{Error, Result};
    use crate::project::continuity::swap::*;
    use crate::project::Project;

    #[test]
    fn swap_settings_default_to_the_plain_swap() {
        let settings = Project::default().swap.settings();
        assert_eq!(settings.order, SwapOrder::OldFirst);
        assert!(!settings.is_ledger_kept());
        assert!(!settings.is_installed_event_skipped);
        assert!(settings.in_place.should_apply_locales && settings.in_place.should_apply_rulesets);
        assert_eq!(settings.restored_globals, DEFAULT_RESTORED_GLOBALS);
    }

    #[test]
    fn swap_settings_are_read_in_kebab_case() -> Result<()> {
        let text = r#"
            [swap]
            track-main-world = true
            order = "new-first"
            cleanup-selectors = ["[data-cover]"]
            reload-tabs-for = ["content-scripts/main-world.js"]
            rerun-after-background-swap = ["content-scripts/music.js"]
            fire-installed-event = false
            injected-scripts = ["youtube-page.js"]
            restore-globals = ["fetch"]
            apply-without-reload = ["locales", "rulesets"]

            [[swap.replay-events]]
            script = "content-scripts/document-worker.js"
            target = "document"
            type = "yt-navigate-finish"
        "#;
        let project: Project =
            toml::from_str(text).map_err(|error| Error::Config(error.to_string()))?;
        let settings = project.swap.settings();
        assert!(settings.is_main_world_tracked);
        assert_eq!(settings.order, SwapOrder::NewFirst);
        assert!(settings.is_installed_event_skipped);
        assert!(settings.is_reloaded_for("content-scripts/main-world.js"));
        assert_eq!(settings.restored_globals, ["fetch"]);
        assert!(settings.in_place.should_apply_locales && settings.in_place.should_apply_rulesets);
        let replay = settings
            .replays_of("content-scripts/document-worker.js")
            .next();
        assert_eq!(
            replay.map(|event| event.kind.as_str()),
            Some("yt-navigate-finish")
        );
        Ok(())
    }

    #[test]
    fn a_misspelled_swap_value_is_an_error() {
        assert!(toml::from_str::<Project>("[swap]\norder = \"newest-first\"").is_err());
        let replay = "[[swap.replay-events]]\nscript = \"a.js\"\ntarget = \"body\"\ntype = \"x\"";
        assert!(toml::from_str::<Project>(replay).is_err());
    }
}
