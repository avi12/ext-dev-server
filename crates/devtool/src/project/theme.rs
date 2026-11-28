//! `[theme]`: how a rebuilt theme is repainted.

use serde::Deserialize;

/// How a theme is repainted after a rebuild.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeSettings {
    /// The Chromium route; Firefox always installs the theme again, which repaints it in place.
    pub repaint: ThemeRepaint,
}

/// How a Chromium browser is made to repaint a rebuilt theme.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeRepaint {
    /// Load the theme again over the debugging pipe, then have a library injected into the
    /// browser the dev server launched repaint it through the browser's own theme-change
    /// handling (Windows; elsewhere the reload alone).
    #[default]
    Native,
    /// Only load the theme again over the debugging pipe.
    Reload,
}
