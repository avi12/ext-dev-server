//! The development build, and which of its outputs differ byte for byte from the build before.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use dev_hot::orchestrator::{Build, Builder};
use dev_hot::refresh::{PageRefresh, MANIFEST_FILE};
use dev_hot::swap::SwapSettings;
use tokio::time::sleep;

use crate::browser::Browser;
use crate::error::{Error, Result};
use crate::launcher::log::log_output;
use crate::launcher::log_event;
use crate::process::Invocation;
use crate::project::BuildSettings;

const DEVELOPMENT_MODE: &str = "development";
/// Read by `wxt.config.ts`: inline source maps, which the browser's debugger can always load.
const INLINE_SOURCEMAPS_VARIABLE: &str = "WXT_INLINE_SOURCEMAPS";
/// The browser holds the output files open, so a write can hit a transient Windows lock.
const TRANSIENT_LOCK_MARKERS: [&str; 2] = ["EPERM", "EBUSY"];
const MAX_BUILD_ATTEMPTS: u32 = 3;
const BUILD_RETRY_DELAY: Duration = Duration::from_millis(300);
/// How deep under the project an output folder is looked for (e.g. `dist/chrome-mv3-dev`).
const OUTPUT_SEARCH_DEPTH: u32 = 3;
const SKIPPED_FOLDERS: [&str; 6] = [
    "node_modules",
    ".git",
    "user-profiles",
    "target",
    ".wxt",
    "public",
];

/// Each output file's bytes by its path in the build, written as the manifest names it.
pub(crate) type Snapshot = BTreeMap<String, Vec<u8>>;

pub(super) struct ExtensionBuilder {
    pub(super) project_root: PathBuf,
    pub(super) browser: Browser,
    pub(super) settings: BuildSettings,
    pub(super) output_directory: PathBuf,
    pub(super) swap: Arc<SwapSettings>,
}

fn is_retryable(error: &Error, attempt: u32) -> bool {
    let text = error.to_string();
    attempt < MAX_BUILD_ATTEMPTS
        && TRANSIENT_LOCK_MARKERS
            .iter()
            .any(|marker| text.contains(marker))
}

fn manifest_path(path: &Path, directory: &Path) -> String {
    let relative = path.strip_prefix(directory).unwrap_or(path);
    relative.to_string_lossy().replace('\\', "/")
}

/// Every file under `directory` with its bytes: WXT rewrites each output on every build, often
/// identically, so modified times can't tell a real change from a rewrite.
pub(crate) fn snapshot(directory: &Path) -> Result<Snapshot> {
    let mut files = Snapshot::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        let entries = match std::fs::read_dir(next) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let bytes = std::fs::read(&path)?;
            files.insert(manifest_path(&path, directory), bytes);
        }
    }
    Ok(files)
}

/// Whether a folder can hold a build output: not dependencies, history or the dev server's own.
fn is_searched_folder(name: &str) -> bool {
    !SKIPPED_FOLDERS.contains(&name)
}

/// The newest folder under `project_root`, a few levels down, holding a manifest written since
/// `since`.
fn written_output(project_root: &Path, since: SystemTime) -> Option<PathBuf> {
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    let mut pending = vec![(project_root.to_path_buf(), 0)];
    while let Some((folder, depth)) = pending.pop() {
        let written = std::fs::metadata(folder.join(MANIFEST_FILE))
            .and_then(|metadata| metadata.modified())
            .ok()
            .filter(|written| *written >= since);
        if let Some(written) = written {
            if newest.as_ref().is_none_or(|(time, _)| written > *time) {
                newest = Some((written, folder.clone()));
            }
        }
        let is_deepest = depth == OUTPUT_SEARCH_DEPTH;
        if is_deepest {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        let subfolders = entries
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter(|entry| entry.file_name().to_str().is_some_and(is_searched_folder))
            .map(|entry| (entry.path(), depth + 1));
        pending.extend(subfolders);
    }
    newest.map(|(_time, folder)| folder)
}

/// The files removed.
fn removed_files(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let removed = before.keys().filter(|file| !after.contains_key(*file));
    removed.cloned().collect()
}

/// The files added, removed or rewritten with other bytes.
fn changed_files(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let written = after
        .iter()
        .filter(|(file, bytes)| before.get(*file) != Some(*bytes))
        .map(|(file, _bytes)| file.clone());
    removed_files(before, after)
        .into_iter()
        .chain(written)
        .collect()
}

impl ExtensionBuilder {
    async fn build_once(&self) -> Result<()> {
        let Some((program, arguments)) = self.settings.command.split_first() else {
            return Err(Error::Config("the build command is empty".to_owned()));
        };
        let invocation = Invocation::new(program)
            .args(arguments)
            .args(["--browser", self.browser.build_target()])
            .args(["--mode", DEVELOPMENT_MODE])
            .current_directory(&self.project_root)
            .env(INLINE_SOURCEMAPS_VARIABLE, "1");
        let invocation = self
            .settings
            .env
            .iter()
            .fold(invocation, |invocation, (name, value)| {
                invocation.env(name, value)
            });
        let (is_built, output) = invocation.capture_all().await?;
        for line in output.lines() {
            log_output(line.trim_end());
        }
        if is_built {
            return Ok(());
        }
        Err(Error::Build(output.trim().to_owned()))
    }

    pub(super) async fn build_with_lock_retry(&self) -> Result<()> {
        let mut attempt = 1;
        loop {
            match self.build_once().await {
                Err(error) if is_retryable(&error, attempt) => sleep(BUILD_RETRY_DELAY).await,
                outcome => return outcome,
            }
            attempt += 1;
        }
    }

    /// The first build; when nothing landed in the configured output folder (a project with its
    /// own `outDir` and no `devserver.toml`), the folder whose manifest this build wrote is used.
    pub(super) async fn first_build(&mut self) -> Result<()> {
        let started = SystemTime::now();
        self.build_with_lock_retry().await?;
        if self.output_directory.join(MANIFEST_FILE).is_file() {
            return Ok(());
        }
        let Some(found) = written_output(&self.project_root, started) else {
            return Err(Error::Build(format!(
                "the build wrote no {MANIFEST_FILE} in {} - set output-directory and output-template in devserver.toml",
                self.output_directory.display()
            )));
        };
        log_event(&format!(
            "The build wrote to {} - using it (set output-directory in devserver.toml to skip the search)",
            found.display()
        ));
        self.output_directory = found;
        Ok(())
    }

    async fn compared_build(&self) -> Result<Build> {
        let output = &self.output_directory;
        let before = snapshot(output)?;
        self.build_with_lock_retry().await?;
        let after = snapshot(output)?;
        Ok(Build {
            changed_files: changed_files(&before, &after),
            removed_files: removed_files(&before, &after),
            refresh: PageRefresh::read(output, Arc::clone(&self.swap))?,
        })
    }
}

impl Builder for ExtensionBuilder {
    async fn build(&mut self) -> dev_hot::Result<Build> {
        self.compared_build()
            .await
            .map_err(|error| dev_hot::Error::Host {
                message: error.to_string(),
            })
    }
}

#[cfg(test)]
mod tests {
    use crate::launcher::build::*;

    #[test]
    fn changes_follow_the_bytes_not_the_rewrite() -> Result<()> {
        let root = std::env::temp_dir().join(format!("dev-snapshot-{}", std::process::id()));
        std::fs::create_dir_all(root.join("nested"))?;
        let file = root.join("nested").join("a.js");
        std::fs::write(&file, "1")?;
        let first = snapshot(&root)?;
        std::fs::write(&file, "1")?;
        let rewritten = snapshot(&root)?;
        std::fs::write(&file, "2")?;
        let edited = snapshot(&root)?;
        std::fs::remove_dir_all(&root)?;
        assert_eq!(changed_files(&first, &rewritten), Vec::<String>::new());
        assert_eq!(changed_files(&first, &edited), ["nested/a.js"]);
        assert_eq!(changed_files(&first, &Snapshot::new()), ["nested/a.js"]);
        Ok(())
    }
}
