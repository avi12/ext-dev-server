//! `[pages]`: how the extension's own pages take a rebuild.

use std::collections::{BTreeMap, BTreeSet};

use dev_hot::extension::pages::PagePolicy;
use serde::Deserialize;

/// How the extension's own pages (popup, options, side panel, offscreen documents...) take a
/// rebuild. A page with no entry reloads in place; a change to its stylesheets alone always swaps
/// them in place.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Pages {
    /// Pages the extension keeps open in the background, such as an offscreen document: touched
    /// only when their own output changed, and then closed for the extension to make again.
    pub keep_alive: BTreeSet<String>,
    /// Each page's policy by its path in the build (`"popup.html" = "hot"`): `reload` reloads it in
    /// place keeping its scroll position, `hot` swaps changed Svelte components keeping state.
    #[serde(flatten)]
    pub policies: BTreeMap<String, PagePolicy>,
}
