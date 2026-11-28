//! `[crx]`: where `devtool crx` finds the Chrome production build and writes the packed `.crx`.

use std::path::PathBuf;

use serde::Deserialize;

const DEFAULT_SOURCE: &str = "build/chrome-mv3-production";
const DEFAULT_OUTPUT_DIRECTORY: &str = "build";
const DEFAULT_KEY: &str = "keys/chrome.pem";

/// Where the packer reads and writes, relative to the project root.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct CrxSettings {
    /// The Chrome production build to pack.
    pub source: PathBuf,
    /// Where `<name>-<version>-chrome.crx` is written.
    pub output_directory: PathBuf,
    /// The private key that fixes the extension ID; created on the first run when missing.
    pub key: PathBuf,
}

impl Default for CrxSettings {
    fn default() -> Self {
        Self {
            source: PathBuf::from(DEFAULT_SOURCE),
            output_directory: PathBuf::from(DEFAULT_OUTPUT_DIRECTORY),
            key: PathBuf::from(DEFAULT_KEY),
        }
    }
}
