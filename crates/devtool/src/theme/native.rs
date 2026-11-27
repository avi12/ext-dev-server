//! The repaint library's life in one dev browser: built from this workspace, staged as a copy whose
//! name carries a session private to this run (a mapped library locks its file, so each load gets
//! its own copy), loaded only into the browser process this server launched, signalled on every
//! theme rebuild, and swapped for a fresh copy when the library itself was rebuilt.

use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use theme_inject::names::{staged_file_name, Signal, STAGED_PREFIX};

use crate::error::{Error, Result};
use crate::launcher::log_event;
use crate::process::Invocation;
use crate::profile::confirm_launched_browser;

const LIBRARY_PACKAGE: &str = "theme-native";
const LIBRARY_FILE: &str = "theme_native.dll";
const RELEASE_PROFILE: &str = "release";
const WORKSPACE_MANIFEST: &str = "../../Cargo.toml";
/// Beside the dev profiles, which projects already keep out of version control.
const STAGING_FOLDER: &str = "theme-native";
/// How long a library told to unload may take before a new copy is loaded anyway.
const UNLOAD_TIMEOUT: Duration = Duration::from_secs(3);

/// The staged copy loaded in the browser, and the build it was copied from.
#[derive(Debug)]
struct Loaded {
    staged: PathBuf,
    built_at: SystemTime,
}

/// The repaint library loaded in the browser this server launched.
#[derive(Debug)]
pub(crate) struct NativeRepaint {
    pid: u32,
    session: String,
    library: PathBuf,
    staging: PathBuf,
    loaded: Mutex<Option<Loaded>>,
}

fn new_session() -> String {
    let token = RandomState::new().hash_one((std::process::id(), SystemTime::now()));
    format!("{token:016x}")
}

/// The target folder this binary was built into (`<target>/<profile>/devtool.exe`).
fn target_directory() -> Result<PathBuf> {
    let executable = std::env::current_exe()?;
    executable
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::Tool("the dev server's binary has no target folder".to_owned()))
}

/// Builds the library from this workspace into the same target folder as the server.
async fn build_library() -> Result<PathBuf> {
    let target = target_directory()?;
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join(WORKSPACE_MANIFEST);
    Invocation::new("cargo")
        .args([
            "build",
            "--quiet",
            "--release",
            "--package",
            LIBRARY_PACKAGE,
        ])
        .args([Path::new("--manifest-path"), &manifest])
        .args([Path::new("--target-dir"), &target])
        .capture_checked()
        .await?;
    Ok(target.join(RELEASE_PROFILE).join(LIBRARY_FILE))
}

fn modified(path: &Path) -> Result<SystemTime> {
    Ok(std::fs::metadata(path)?.modified()?)
}

/// Removes the copies earlier sessions left; one a browser still holds stays until it closes.
fn remove_stale_copies(staging: &Path) {
    let Ok(entries) = std::fs::read_dir(staging) else {
        return;
    };
    let copies = entries.filter_map(std::result::Result::ok).filter(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGED_PREFIX)
    });
    for copy in copies {
        std::fs::remove_file(copy.path()).ok();
    }
}

impl NativeRepaint {
    /// Builds and loads the library into `launched_pid`, once the system's process listing confirms
    /// it is the main process of the browser this server started on `profile`; none (logged) when it
    /// can't be confirmed or the library can't be loaded, and the theme then repaints by the
    /// browser's driver alone.
    pub(crate) async fn start(launched_pid: u32, profile: &Path) -> Option<Self> {
        match Self::try_start(launched_pid, profile).await {
            Ok(native) => native,
            Err(error) => {
                log_event(&format!("Native theme repaint is off: {error}"));
                None
            }
        }
    }

    async fn try_start(launched_pid: u32, profile: &Path) -> Result<Option<Self>> {
        if !confirm_launched_browser(launched_pid, profile).await? {
            log_event(&format!(
                "Native theme repaint is off: process {launched_pid} could not be confirmed as the browser launched on {}",
                profile.display()
            ));
            return Ok(None);
        }
        let library = build_library().await?;
        let staging = profile.parent().unwrap_or(profile).join(STAGING_FOLDER);
        std::fs::create_dir_all(&staging)?;
        remove_stale_copies(&staging);
        let native = Self {
            pid: launched_pid,
            session: new_session(),
            library,
            staging,
            loaded: Mutex::new(None),
        };
        native.load()?;
        log_event(&format!(
            "Native theme repaint loaded into the dev browser (process {launched_pid})"
        ));
        Ok(Some(native))
    }

    /// Stages a fresh copy and loads it, after the loaded one (if any) unloaded.
    fn load(&self) -> Result<()> {
        let mut loaded = self.loaded.lock().map_err(|_poisoned| {
            Error::Tool("the repaint library's state is poisoned".to_owned())
        })?;
        if let Some(previous) = loaded.take() {
            theme_inject::signal(&self.session, self.pid, Signal::Unload);
            if !theme_inject::wait_until_unloaded(&self.session, self.pid, UNLOAD_TIMEOUT) {
                log_event("The previous repaint library did not unload in time");
            }
            std::fs::remove_file(&previous.staged).ok();
        }
        let built_at = modified(&self.library)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis());
        let staged = self.staging.join(staged_file_name(&self.session, stamp));
        std::fs::copy(&self.library, &staged)?;
        theme_inject::inject(self.pid, &staged)
            .map_err(|error| Error::Tool(format!("loading the repaint library: {error}")))?;
        *loaded = Some(Loaded { staged, built_at });
        Ok(())
    }

    fn is_library_rebuilt(&self) -> bool {
        let Ok(loaded) = self.loaded.lock() else {
            return false;
        };
        let built_at = modified(&self.library).ok();
        loaded
            .as_ref()
            .is_none_or(|loaded| built_at.is_some_and(|built_at| built_at != loaded.built_at))
    }

    fn repaint_blocking(&self) -> Result<()> {
        if self.is_library_rebuilt() {
            self.load()?;
        }
        if !theme_inject::signal(&self.session, self.pid, Signal::Repaint) {
            return Err(Error::Tool(
                "the repaint library is no longer loaded in the dev browser".to_owned(),
            ));
        }
        Ok(())
    }

    /// Signals the library to repaint, swapping in a fresh copy first when the library was rebuilt;
    /// a failure is logged, since the browser's driver already put the theme in place.
    pub(crate) fn repaint(&self) {
        let outcome = tokio::task::block_in_place(|| self.repaint_blocking());
        if let Err(error) = outcome {
            log_event(&format!("Native theme repaint skipped: {error}"));
        }
    }
}
