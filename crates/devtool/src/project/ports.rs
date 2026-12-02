//! `[ports]`: the preferred debugging port per Chromium browser.

use serde::Deserialize;

const DEFAULT_CHROME_PORT: u16 = 9333;
const DEFAULT_EDGE_PORT: u16 = 9336;
pub(super) const DEFAULT_OPERA_PORT: u16 = 9340;

/// The preferred debugging port per Chromium browser.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ports {
    /// Chrome's port.
    pub chrome: u16,
    /// Edge's port.
    pub edge: u16,
    /// Opera's port.
    pub opera: u16,
}

impl Default for Ports {
    fn default() -> Self {
        Self {
            chrome: DEFAULT_CHROME_PORT,
            edge: DEFAULT_EDGE_PORT,
            opera: DEFAULT_OPERA_PORT,
        }
    }
}
