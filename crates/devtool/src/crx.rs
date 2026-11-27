//! `devtool crx`: packs the Chrome production build into a signed `.crx` for GitHub releases. The
//! private key lives in the gitignored `keys/` folder and is created on the first run - keep it,
//! since it fixes the extension ID.

use std::path::Path;

use serde::Deserialize;

use crate::browser::chromium::find_binary;
use crate::browser::Browser;
use crate::error::{Error, Result};
use crate::process::Invocation;
use crate::profile::Environment;

const BUILD_DIRECTORY: &str = "build/chrome-mv3-production";
const KEY_PATH: &str = "keys/chrome.pem";
/// A profile of its own, so a running Chrome does not take the packing over and exit early.
const PROFILE_DIRECTORY: &str = "user-profiles/crx-packer";

#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
}

async fn pack(root: &Path) -> Result<()> {
    let environment = Environment::read(root);
    let source = root.join(BUILD_DIRECTORY);
    if !source.is_dir() {
        return Err(Error::Build(format!(
            "{BUILD_DIRECTORY} is missing - run `bun run zip` first"
        )));
    }
    // Chrome writes both next to the folder it packs
    let packed = source.with_extension("crx");
    let generated_key = source.with_extension("pem");
    let key = root.join(KEY_PATH);
    let mut args = vec![
        format!("--pack-extension={}", source.display()),
        format!("--user-data-dir={}", root.join(PROFILE_DIRECTORY).display()),
        "--no-message-box".to_owned(),
    ];
    let has_key = key.is_file();
    if has_key {
        args.push(format!("--pack-extension-key={}", key.display()));
    }
    if packed.is_file() {
        tokio::fs::remove_file(&packed).await?;
    }
    Invocation::new(find_binary(Browser::Chrome, &environment)?)
        .args(args)
        .capture_checked()
        .await?;
    if !has_key {
        tokio::fs::create_dir_all(key.with_file_name("")).await?;
        tokio::fs::rename(&generated_key, &key).await?;
    }
    let package = tokio::fs::read_to_string(root.join("package.json")).await?;
    let Package { name, version } = serde_json::from_str(&package)?;
    let release = root.join(format!("build/{name}-{version}-chrome.crx"));
    tokio::fs::rename(&packed, &release).await?;
    crate::launcher::log_event(&format!("Packed {}", release.display()));
    Ok(())
}

/// Packs the build of the project in the current directory.
/// Packs the current project's Chrome production build.
pub async fn run() -> Result<()> {
    pack(&std::env::current_dir()?).await
}
