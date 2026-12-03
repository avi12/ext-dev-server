//! A Chromium dev profile: its own user-data directory, seeded once from the real profile so the
//! dev browser carries the `YouTube` session, and never writing to the real one.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::browser::Browser;
use crate::error::Result;
use crate::launcher::log_event;
use crate::profile::{clone_files, Environment};

pub(crate) const CHROMIUM_PROFILE_NAME: &str = "Default";
const SEEDED_SENTINEL: &str = ".seeded";
/// Where a browser keeps the windows it restores on its next launch.
const SESSIONS_DIRECTORY: &str = "Sessions";
/// Names the real Chrome profile to seed from, when it is not the default one.
const SOURCE_PROFILE_VARIABLE: &str = "DEV_CHROME_SOURCE_PROFILE";
/// Where Chrome lists a profile's extensions, an unpacked one by the folder it loads from.
const EXTENSION_LIST_FILES: [&str; 2] = ["Preferences", "Secure Preferences"];
/// Holds the key that decrypts the cookies.
const USER_DATA_FILES: [&str; 1] = ["Local State"];
/// Settings and session only: cache, extensions and storage are skipped so the browser starts lean.
const PROFILE_FILES: [&str; 12] = [
    "Preferences",
    "Secure Preferences",
    "Bookmarks",
    "Login Data",
    "Login Data For Account",
    "History",
    "Favicons",
    "Web Data",
    "Top Sites",
    "Network/Cookies",
    "Network/Network Persistent State",
    "Network/TransportSecurity",
];

pub(crate) fn user_data_directory(browser: Browser, environment: &Environment) -> PathBuf {
    if cfg!(windows) {
        let (root, relative) = match browser {
            Browser::Opera => ("APPDATA", "Opera Software/Opera Stable"),
            Browser::Edge => ("LOCALAPPDATA", "Microsoft/Edge/User Data"),
            Browser::Chrome | Browser::Firefox | Browser::FirefoxAndroid => {
                ("LOCALAPPDATA", "Google/Chrome/User Data")
            }
        };
        return environment.directory(root).join(relative);
    }
    let relative = match (browser, cfg!(target_os = "macos")) {
        (Browser::Opera, true) => "Library/Application Support/com.operasoftware.Opera",
        (Browser::Opera, false) => ".config/opera",
        (Browser::Edge, true) => "Library/Application Support/Microsoft Edge",
        (Browser::Edge, false) => ".config/microsoft-edge",
        (Browser::Chrome | Browser::Firefox | Browser::FirefoxAndroid, true) => {
            "Library/Application Support/Google/Chrome"
        }
        (Browser::Chrome | Browser::Firefox | Browser::FirefoxAndroid, false) => {
            ".config/google-chrome"
        }
    };
    environment.home().join(relative)
}

/// The object under `key`, replacing whatever else sits there.
fn object<'map>(
    map: &'map mut Map<String, Value>,
    key: &str,
) -> Option<&'map mut Map<String, Value>> {
    let entry = map.entry(key).or_insert_with(|| json!({}));
    if !entry.is_object() {
        *entry = json!({});
    }
    entry.as_object_mut()
}

/// Reloading an unpacked extension needs developer mode, which a cloned profile may have off. Its
/// `protection` hashes no longer match the edited preferences, so they go.
fn with_developer_mode(stored: &str) -> Value {
    let mut preferences: Map<String, Value> = serde_json::from_str(stored).unwrap_or_default();
    preferences.remove("protection");
    if let Some(interface) =
        object(&mut preferences, "extensions").and_then(|map| object(map, "ui"))
    {
        interface.insert("developer_mode".to_owned(), Value::Bool(true));
    }
    Value::Object(preferences)
}

/// The preferences without the real profile's extensions. Their folders are skipped, but an unpacked
/// extension loads from its own folder on disk, and the copy would load it beside the build under
/// test, enabled too: the state it was disabled in is vouched for by `protection` hashes that no
/// longer match. `None` when the file is not JSON, which leaves it as it is.
fn without_extensions(stored: &str) -> Option<Value> {
    let mut preferences: Map<String, Value> = serde_json::from_str(stored).ok()?;
    preferences.remove("protection");
    if let Some(extensions) = preferences
        .get_mut("extensions")
        .and_then(Value::as_object_mut)
    {
        extensions.remove("settings");
    }
    Some(Value::Object(preferences))
}

fn forget_extensions(file: &Path) -> std::io::Result<()> {
    let Some(preferences) = std::fs::read_to_string(file)
        .ok()
        .and_then(|stored| without_extensions(&stored))
    else {
        return Ok(());
    };
    std::fs::write(file, preferences.to_string())
}

fn source_profile_name(browser: Browser, environment: &Environment) -> &str {
    environment
        .get(SOURCE_PROFILE_VARIABLE)
        .filter(|_| browser == Browser::Chrome)
        .unwrap_or(CHROMIUM_PROFILE_NAME)
}

fn forget_last_session(profile: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(profile.join(SESSIONS_DIRECTORY)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

pub(crate) async fn setup(
    profile: &Path,
    browser: Browser,
    environment: &Environment,
) -> Result<()> {
    let default = profile.join(CHROMIUM_PROFILE_NAME);
    let sentinel = default.join(SEEDED_SENTINEL);
    let source = user_data_directory(browser, environment);
    let source_profile = source.join(source_profile_name(browser, environment));
    let should_seed = !sentinel.exists() && source_profile.is_dir();
    if should_seed {
        log_event(&format!(
            "Seeding the dev {} profile from {}",
            browser.name(),
            source_profile.display()
        ));
        clone_files(&source, profile, &USER_DATA_FILES).await?;
        clone_files(&source_profile, &default, &PROFILE_FILES).await?;
        for file in EXTENSION_LIST_FILES {
            forget_extensions(&default.join(file))?;
        }
    }
    std::fs::create_dir_all(&default)?;
    // Opera opens its own first window, restoring the last session's tabs beside one more start
    // page each time. The others start with no window and so restore nothing
    let is_opera = browser == Browser::Opera;
    if is_opera {
        forget_last_session(&default)?;
    }
    let preferences = default.join("Preferences");
    let stored = std::fs::read_to_string(&preferences).unwrap_or_default();
    std::fs::write(preferences, with_developer_mode(&stored).to_string())?;
    std::fs::write(sentinel, "")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::profile::chromium::*;

    #[test]
    fn developer_mode_is_added_without_losing_preferences() {
        let next = with_developer_mode(r#"{"a":1,"protection":{},"extensions":{"b":2}}"#);
        assert_eq!(
            next,
            json!({"a":1,"extensions":{"b":2,"ui":{"developer_mode":true}}})
        );
        assert_eq!(
            with_developer_mode("not json"),
            json!({"extensions":{"ui":{"developer_mode":true}}})
        );
    }

    #[test]
    fn real_extensions_are_dropped_with_their_hashes() {
        let next = without_extensions(
            r#"{"a":1,"protection":{"macs":{}},"extensions":{"settings":{"abc":{"path":"C:/x"}},"ui":{"b":2}}}"#,
        );
        assert_eq!(next, Some(json!({"a":1,"extensions":{"ui":{"b":2}}})));
        assert_eq!(without_extensions("not json"), None);
    }
}
