//! What is asked of Firefox as a whole: its preferences, caches, themes and the tables it loads the
//! add-on into, and the hook it runs in every content process.

pub(super) mod caches;
pub(super) mod icons;
pub(super) mod manifest;
pub(super) mod messages;
pub(super) mod prefs;
pub(super) mod process_script;
pub(super) mod rulesets;
pub(super) mod theme;
