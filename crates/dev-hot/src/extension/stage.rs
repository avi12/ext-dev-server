//! A fresh copy of a theme for every load, under an identity no earlier load had. A browser applies
//! a different theme as a whole: colors, tints and pictures, in every window and open new tab page,
//! where the same one loaded again keeps pictures it already drew. The build output itself is left
//! as it is.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::extension::refresh::MANIFEST_FILE;

/// A Chromium manifest's `key` fixes the extension's id wherever it is loaded from.
const CHROMIUM_IDENTITY_KEY: &str = "key";
const GECKO_SETTINGS_KEY: &str = "browser_specific_settings";
/// The older spelling of `browser_specific_settings`.
const LEGACY_GECKO_SETTINGS_KEY: &str = "applications";
const GECKO_ID_SUFFIX: &str = "@ext-dev-server";

/// What a browser tells one theme from another by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeIdentity {
    /// The folder the theme is loaded from, unless the manifest has a `key`.
    Folder,
    /// The add-on id the manifest gives Firefox.
    GeckoId,
}

/// The folder holding one session's theme copies.
#[derive(Debug)]
pub struct Stages(PathBuf);

fn ignoring_missing(removed: std::io::Result<()>) -> std::io::Result<()> {
    match removed {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// The manifest of the copy made at `moment`, rewritten so the browser takes it for a theme of its
/// own.
fn identified(manifest: &str, identity: ThemeIdentity, moment: u128) -> serde_json::Result<String> {
    let mut manifest: Value = serde_json::from_str(manifest)?;
    if let Some(fields) = manifest.as_object_mut() {
        match identity {
            ThemeIdentity::Folder => {
                fields.remove(CHROMIUM_IDENTITY_KEY);
            }
            ThemeIdentity::GeckoId => {
                fields.remove(LEGACY_GECKO_SETTINGS_KEY);
                let id = format!("theme-{moment}{GECKO_ID_SUFFIX}");
                let settings = json!({ "gecko": { "id": id } });
                fields.insert(GECKO_SETTINGS_KEY.to_owned(), settings);
            }
        }
    }
    serde_json::to_string_pretty(&manifest)
}

impl Stages {
    /// Empties `root` of what an earlier session left; no browser may be running on it.
    pub fn new(root: PathBuf) -> std::io::Result<Self> {
        ignoring_missing(std::fs::remove_dir_all(&root))?;
        Ok(Self(root))
    }

    /// Copies the theme built in `build` into a folder no earlier load used.
    pub fn stage(&self, build: &Path, identity: ThemeIdentity) -> std::io::Result<PathBuf> {
        let moment = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let directory = self.0.join(moment.to_string());
        copy(build, &directory)?;
        let manifest = directory.join(MANIFEST_FILE);
        let rewritten = identified(&std::fs::read_to_string(&manifest)?, identity, moment)?;
        std::fs::write(manifest, rewritten)?;
        Ok(directory)
    }

    /// Removes every copy but `kept`. One the browser still holds a file of stays until a later
    /// call or the next session.
    pub fn discard_all_but(&self, kept: &Path) {
        let copies = std::fs::read_dir(&self.0).into_iter().flatten().flatten();
        for superseded in copies.map(|entry| entry.path()).filter(|path| path != kept) {
            if let Err(error) = std::fs::remove_dir_all(&superseded) {
                tracing::debug!("an earlier theme copy stays for now: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::extension::stage::*;

    const MOMENT: u128 = 7;

    #[test]
    fn a_copy_loses_the_identity_its_manifest_fixes() -> serde_json::Result<()> {
        let chromium = identified(r#"{"key":"abc","theme":{}}"#, ThemeIdentity::Folder, MOMENT)?;
        assert!(!chromium.contains("abc"));
        let manifest = r#"{"applications":{"gecko":{"id":"a@b"}},"theme":{}}"#;
        let gecko = identified(manifest, ThemeIdentity::GeckoId, MOMENT)?;
        assert!(gecko.contains("theme-7@ext-dev-server") && !gecko.contains("a@b"));
        Ok(())
    }
}
