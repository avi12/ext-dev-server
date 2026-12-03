//! The development build, and which of its outputs differ byte for byte from the build before.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use dev_hot::changes::DEVELOPMENT_MODE;
use dev_hot::continuity::swap::SwapSettings;
use dev_hot::extension::refresh::{PageRefresh, MANIFEST_FILE};
use dev_hot::orchestrator::{Build, Builder};
use tokio::time::sleep;

use crate::browser::Browser;
use crate::error::{Error, Result};
use crate::launcher::log::log_output;
use crate::launcher::log_event;
use crate::launcher::prebuilt::Prebuilt;
use crate::launcher::restart_notice::LaunchSettings;
use crate::process::Invocation;
use crate::project::BuildSettings;
use crate::snapshot::{changed_files, removed_files, snapshot_in_background, Snapshot};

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

pub(super) struct ExtensionBuilder {
    pub(super) project_root: PathBuf,
    pub(super) browser: Browser,
    pub(super) settings: BuildSettings,
    /// Built elsewhere: nothing runs, its folder is only brought up to date.
    pub(super) prebuilt: Option<Prebuilt>,
    pub(super) output_directory: PathBuf,
    pub(super) swap: Arc<SwapSettings>,
    /// The output as the last successful build wrote it. The folder itself can differ since: on
    /// Firefox each hot page's bundle is written over its built entry script.
    pub(super) built: Snapshot,
    pub(super) launched: LaunchSettings,
}

fn is_retryable(error: &Error, attempt: u32) -> bool {
    let text = error.to_string();
    attempt < MAX_BUILD_ATTEMPTS
        && TRANSIENT_LOCK_MARKERS
            .iter()
            .any(|marker| text.contains(marker))
}

/// Whether a folder can hold a build output: not dependencies, history or the dev server's own.
fn is_searched_folder(name: &str) -> bool {
    !SKIPPED_FOLDERS.contains(&name)
}

/// When `file` was last written, if it was since `since`.
fn written_since(file: &Path, since: SystemTime) -> Option<SystemTime> {
    std::fs::metadata(file)
        .and_then(|metadata| metadata.modified())
        .ok()
        .filter(|written| *written >= since)
}

/// The newest folder under `project_root`, a few levels down, holding a manifest written since
/// `since`.
fn written_output(project_root: &Path, since: SystemTime) -> Option<PathBuf> {
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    let mut pending = vec![(project_root.to_path_buf(), 0)];
    while let Some((folder, depth)) = pending.pop() {
        let written = written_since(&folder.join(MANIFEST_FILE), since);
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

impl ExtensionBuilder {
    async fn build_once(&self) -> Result<()> {
        if let Some(prebuilt) = &self.prebuilt {
            return prebuilt.refresh().await;
        }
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
        if self.prebuilt.is_some() {
            self.built = snapshot_in_background(self.output_directory.clone()).await?;
            return Ok(());
        }
        let manifest = self.output_directory.join(MANIFEST_FILE);
        let is_rewritten = written_since(&manifest, started).is_some();
        let found = if is_rewritten {
            None
        } else {
            written_output(&self.project_root, started)
        };
        // An older manifest there may be left over from the other manifest version's build
        let is_configured = found.is_none() && manifest.is_file();
        if is_configured {
            self.built = snapshot_in_background(self.output_directory.clone()).await?;
            return Ok(());
        }
        let Some(found) = found else {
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
        self.built = snapshot_in_background(self.output_directory.clone()).await?;
        Ok(())
    }

    async fn compared_build(&mut self) -> Result<Build> {
        self.build_with_lock_retry().await?;
        // The output is hashed while the manifest is read: neither waits on the other
        let output = self.output_directory.clone();
        let swap = Arc::clone(&self.swap);
        let reading = tokio::task::spawn_blocking(move || PageRefresh::read(&output, swap));
        let hashing = snapshot_in_background(self.output_directory.clone());
        let (after, refresh) = tokio::try_join!(hashing, async {
            let read = reading.await.map_err(std::io::Error::other)?;
            Ok(read?)
        })?;
        let build = Build {
            changed_files: changed_files(&self.built, &after),
            removed_files: removed_files(&self.built, &after),
            refresh,
        };
        self.built = after;
        self.launched.check(self.browser, &self.output_directory);
        Ok(build)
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

    /// Longer than a file time's resolution.
    const FILE_TIME_MARGIN: Duration = Duration::from_millis(100);

    #[tokio::test]
    async fn a_file_overwritten_after_a_build_is_no_change_of_the_next() -> Result<()> {
        let root = std::env::temp_dir().join(format!("dev-overwritten-{}", std::process::id()));
        std::fs::create_dir_all(root.join("out"))?;
        std::fs::write(root.join("out").join(MANIFEST_FILE), "{}")?;
        // Git runs the alias in a shell, which takes the appended build arguments for `true`
        let command = [
            "git",
            "-c",
            "alias.rebuild=!printf built > out/popup.js; true",
            "rebuild",
        ];
        let mut builder = ExtensionBuilder {
            project_root: root.clone(),
            browser: Browser::Firefox,
            settings: BuildSettings {
                command: command.map(str::to_owned).to_vec(),
                ..BuildSettings::default()
            },
            prebuilt: None,
            output_directory: root.join("out"),
            swap: Arc::default(),
            built: Snapshot::default(),
            launched: LaunchSettings::new(Arc::default()),
        };
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&root)
            .status()?;
        builder.first_build().await?;
        std::fs::write(root.join("out").join("popup.js"), "the hot bundle")?;
        let rebuilt = builder.compared_build().await?;
        std::fs::remove_dir_all(&root)?;
        assert_eq!(rebuilt.changed_files, Vec::<String>::new());
        Ok(())
    }

    #[tokio::test]
    async fn a_leftover_manifest_loses_to_the_folder_the_build_wrote() -> Result<()> {
        let root = std::env::temp_dir().join(format!("dev-leftover-{}", std::process::id()));
        std::fs::create_dir_all(root.join("mv3"))?;
        std::fs::create_dir_all(root.join("mv2"))?;
        std::fs::write(root.join("mv3").join(MANIFEST_FILE), "{}")?;
        // The leftover has to be older than the build by more than a file time's resolution
        sleep(FILE_TIME_MARGIN).await;
        let command = [
            "git",
            "-c",
            "alias.rebuild=!sleep 1; printf {} > mv2/manifest.json; true",
            "rebuild",
        ];
        let mut builder = ExtensionBuilder {
            project_root: root.clone(),
            browser: Browser::Firefox,
            settings: BuildSettings {
                command: command.map(str::to_owned).to_vec(),
                ..BuildSettings::default()
            },
            prebuilt: None,
            output_directory: root.join("mv3"),
            swap: Arc::default(),
            built: Snapshot::default(),
            launched: LaunchSettings::new(Arc::default()),
        };
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&root)
            .status()?;
        builder.first_build().await?;
        std::fs::remove_dir_all(&root)?;
        assert_eq!(builder.output_directory, root.join("mv2"));
        Ok(())
    }
}
