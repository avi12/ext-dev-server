//! The isolated browser profiles under `user-profiles/`, cloned from the real ones.

pub(crate) mod chromium;
pub(crate) mod firefox;
mod processes;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::Metadata;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dev_hot::changes::env_files;
use dev_hot::extension::stage::Stages;

pub(crate) use self::chromium::CHROMIUM_PROFILE_NAME;
pub(crate) use self::processes::stop_on_profile as stop_leftover_instances;
use crate::browser::Browser;
use crate::error::Result;
use crate::launcher::log_event;

/// Windows error codes of a file another process holds open.
const WINDOWS_SHARING_ERRORS: [i32; 2] = [32, 33];

/// The variables the dev server reads: a non-empty variable of the process environment first, then
/// the build's dotenv cascade. The process environment is never written, so the build keeps reading
/// edited files.
#[derive(Debug, Default)]
pub(crate) struct Environment {
    /// The project whose dotenv files were read.
    pub(crate) root: PathBuf,
    variables: BTreeMap<String, String>,
    /// The names the dotenv files give another value than the process environment, which wins.
    overridden: BTreeSet<String>,
    /// The names asked for, which are the settings in use.
    asked: Mutex<BTreeSet<String>>,
}

impl Environment {
    pub(crate) fn read(project_root: &Path, browser: Browser) -> Self {
        let process = env::vars().filter(|(_name, value)| !value.is_empty());
        Self::layered(project_root, browser, process.collect())
    }

    fn layered(root: &Path, browser: Browser, process: BTreeMap<String, String>) -> Self {
        let mut files = BTreeMap::new();
        let paths = env_files(browser.build_target());
        let read = paths
            .iter()
            .filter_map(|file| dotenvy::from_path_iter(root.join(file)).ok());
        for (name, value) in read.flatten().flatten() {
            files.entry(name).or_insert(value);
        }
        let overridden = files
            .iter()
            .filter(|(name, value)| process.get(*name).is_some_and(|set| set != *value))
            .map(|(name, _value)| name.clone())
            .collect();
        files.extend(process);
        Self {
            root: root.to_path_buf(),
            variables: files,
            overridden,
            asked: Mutex::default(),
        }
    }

    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        if let Ok(mut asked) = self.asked.lock() {
            asked.insert(name.to_owned());
        }
        self.value(name)
    }

    fn value(&self, name: &str) -> Option<&str> {
        // Windows names are case-insensitive, and some shells hand them over upper-cased
        let folded = || {
            self.variables
                .iter()
                .find(|(key, _)| cfg!(windows) && key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value)
        };
        self.variables
            .get(name)
            .or_else(folded)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }

    /// The names asked of this environment whose value `latest` reads differently.
    pub(crate) fn changed_settings(&self, latest: &Self) -> Vec<String> {
        let Ok(asked) = self.asked.lock() else {
            return Vec::new();
        };
        asked
            .iter()
            .filter(|name| self.value(name) != latest.value(name))
            .cloned()
            .collect()
    }

    /// The names whose dotenv value the process environment overrides.
    pub(crate) fn overridden_by_process(&self) -> Vec<String> {
        self.overridden.iter().cloned().collect()
    }

    pub(crate) fn directory(&self, name: &str) -> PathBuf {
        self.get(name).map_or_else(PathBuf::new, PathBuf::from)
    }

    pub(crate) fn home(&self) -> PathBuf {
        self.directory(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
    }
}

/// The profile directory of one browser inside the project's `profiles` folder.
pub(crate) fn directory(profiles: &Path, browser: Browser) -> PathBuf {
    profiles.join(browser.slug())
}

/// The folder of a theme's copies, beside the browser's profile.
pub(crate) fn theme_stages(profile: &Path, browser: Browser) -> std::io::Result<Stages> {
    Stages::new(profile.with_file_name(format!("{}-themes", browser.slug())))
}

/// Copies the files that exist, all at once. A running source browser holds some open, so a locked
/// file is skipped: the dev profile still comes up, just without that file's continuity.
async fn clone_files(source: &Path, destination: &Path, files: &[&str]) -> Result<()> {
    let mut copies = tokio::task::JoinSet::new();
    for file in files {
        let from = source.join(file);
        let to = destination.join(file);
        let name = (*file).to_owned();
        copies.spawn_blocking(move || clone_file(&from, &to, &name));
    }
    while let Some(copied) = copies.join_next().await {
        copied.map_err(std::io::Error::other)??;
    }
    Ok(())
}

/// Copies one file unless it is missing, or already copied: same size and modified time.
fn clone_file(from: &Path, to: &Path, name: &str) -> Result<()> {
    let Some(source) = std::fs::metadata(from).ok().filter(Metadata::is_file) else {
        return Ok(());
    };
    if is_same_file(&source, to) {
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match copy_with_time(from, to, &source) {
        Ok(()) => Ok(()),
        Err(error) if is_locked(&error) => {
            log_event(&format!(
                "Skipped locked profile file (source browser running?): {name}"
            ));
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// Copies `from` and stamps it with the source's modified time, so the next start can skip it.
fn copy_with_time(from: &Path, to: &Path, source: &Metadata) -> std::io::Result<()> {
    std::fs::copy(from, to)?;
    let modified = source.modified()?;
    std::fs::File::options()
        .write(true)
        .open(to)?
        .set_modified(modified)
}

/// Whether `to` already holds the copy: the same size and modified time as the source.
fn is_same_file(source: &Metadata, to: &Path) -> bool {
    let Ok(copied) = std::fs::metadata(to) else {
        return false;
    };
    copied.len() == source.len()
        && matches!((copied.modified(), source.modified()), (Ok(left), Ok(right)) if left == right)
}

fn is_locked(error: &std::io::Error) -> bool {
    let is_sharing_violation = cfg!(windows)
        && error
            .raw_os_error()
            .is_some_and(|code| WINDOWS_SHARING_ERRORS.contains(&code));
    is_sharing_violation || error.kind() == ErrorKind::PermissionDenied
}

#[cfg(test)]
mod tests {
    use crate::profile::*;

    #[test]
    fn settings_follow_the_cascade_and_tell_what_changed() -> Result<()> {
        let root = env::temp_dir().join(format!("dev-environment-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join(".env"), "A=base\nB=base\nC=file")?;
        std::fs::write(root.join(".env.chrome"), "A=chrome")?;
        std::fs::write(root.join(".env.firefox"), "B=firefox")?;
        let process = BTreeMap::from([("C".to_owned(), "process".to_owned())]);
        let read = || Environment::layered(&root, Browser::Chrome, process.clone());
        let launched = read();
        let values = [launched.get("A"), launched.get("B"), launched.get("C")];
        assert_eq!(values, [Some("chrome"), Some("base"), Some("process")]);
        assert_eq!(launched.overridden_by_process(), ["C"]);
        std::fs::write(root.join(".env.development.chrome.local"), "A=local\nD=new")?;
        let changed = launched.changed_settings(&read());
        std::fs::remove_dir_all(&root)?;
        assert_eq!(changed, ["A"]);
        Ok(())
    }

    #[tokio::test]
    async fn only_existing_files_are_cloned() -> Result<()> {
        let root = env::temp_dir().join(format!("dev-clone-{}", std::process::id()));
        std::fs::create_dir_all(root.join("from"))?;
        std::fs::write(root.join("from").join("a"), "1")?;
        clone_files(&root.join("from"), &root.join("to"), &["a", "b"]).await?;
        let cloned = (root.join("to/a").is_file(), root.join("to/b").exists());
        std::fs::remove_dir_all(&root)?;
        assert_eq!(cloned, (true, false));
        Ok(())
    }
}
