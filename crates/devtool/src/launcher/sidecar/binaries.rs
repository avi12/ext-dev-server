//! A sidecar's outputs that may be running, such as a native messaging host the browser started.
//! Windows won't let a running program be overwritten or deleted, yet it can be renamed: each is
//! moved aside and copied back, so the running one keeps its file and the build writes a free one.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::launcher::sidecar::glob::{is_glob_match, watch_root};

/// Ends the name of a file moved aside.
const ASIDE_SUFFIX: &str = ".replaced";

/// Removes the files of `path` moved aside earlier; one still running stays for a later run.
fn remove_leftovers(path: &Path) -> io::Result<()> {
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(());
    };
    let prefix = format!("{}.", name.to_string_lossy());
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let file = entry.file_name();
        let file = file.to_string_lossy();
        let is_leftover = file.starts_with(&prefix) && file.ends_with(ASIDE_SUFFIX);
        if !is_leftover {
            continue;
        }
        if let Err(error) = std::fs::remove_file(entry.path()) {
            tracing::debug!("{file} is still in use: {error}");
        }
    }
    Ok(())
}

fn aside_path(path: &Path) -> PathBuf {
    let moment = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{moment}{ASIDE_SUFFIX}"));
    PathBuf::from(name)
}

/// Copies `aside` to `path`, keeping when it was written so a build tool sees no change.
fn copy_back(aside: &Path, path: &Path) -> io::Result<()> {
    let written = File::open(aside)?.metadata()?.modified()?;
    std::fs::copy(aside, path)?;
    OpenOptions::new()
        .write(true)
        .open(path)?
        .set_modified(written)
}

/// Puts a copy nothing runs in place of the file at `path`; a missing one needs none.
fn free(path: &Path) -> io::Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    remove_leftovers(path)?;
    let aside = aside_path(path);
    std::fs::rename(path, &aside)?;
    if let Err(error) = copy_back(&aside, path) {
        std::fs::rename(&aside, path)?;
        return Err(error);
    }
    if let Err(error) = std::fs::remove_file(&aside) {
        tracing::debug!("{} is running: {error}", path.display());
    }
    Ok(())
}

/// Adds the files at or below `root.join(folder)` that `entry` names to `found`.
fn collect_matches(root: &Path, folder: &str, entry: &str, found: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(root.join(folder)) else {
        return;
    };
    for child in entries.flatten() {
        let name = child.file_name();
        let name = name.to_string_lossy();
        let path = if folder.is_empty() {
            name.into_owned()
        } else {
            format!("{folder}/{name}")
        };
        let is_folder = child.file_type().is_ok_and(|kind| kind.is_dir());
        if is_folder {
            collect_matches(root, &path, entry, found);
        } else if is_glob_match(entry, &path) {
            found.push(path);
        }
    }
}

/// The files `entry` names: itself, or each match of its glob.
fn named_files(root: &Path, entry: &str) -> Vec<String> {
    let folder = watch_root(entry);
    let is_plain = folder == entry;
    if is_plain {
        return vec![entry.to_owned()];
    }
    let mut found = Vec::new();
    collect_matches(root, folder, entry, &mut found);
    found
}

/// Frees each file `binaries` name, relative to `project_root`, for the command to overwrite;
/// returns those that could not be.
pub(super) async fn release(project_root: &Path, binaries: &[String]) -> Vec<(String, io::Error)> {
    if binaries.is_empty() {
        return Vec::new();
    }
    let root = project_root.to_path_buf();
    let binaries = binaries.to_vec();
    let releasing = tokio::task::spawn_blocking(move || {
        binaries
            .iter()
            .flat_map(|entry| named_files(&root, entry))
            .filter_map(|binary| {
                let error = free(&root.join(&binary)).err()?;
                Some((binary, error))
            })
            .collect()
    });
    releasing.await.unwrap_or_else(|error| {
        tracing::warn!("the sidecar's binaries were not moved aside: {error}");
        Vec::new()
    })
}

#[cfg(test)]
mod tests {
    use crate::launcher::sidecar::binaries::*;

    #[tokio::test]
    async fn a_binary_is_replaced_by_an_equal_copy_and_leftovers_go() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("dev-binaries-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        let binary = root.join("host.exe");
        std::fs::write(&binary, "built")?;
        let leftover = root.join(format!("host.exe.1{ASIDE_SUFFIX}"));
        std::fs::write(&leftover, "old")?;
        let written = std::fs::metadata(&binary)?.modified()?;
        let names = ["host.exe".to_owned(), "missing".to_owned()];
        assert!(release(&root, &names).await.is_empty());
        assert_eq!(std::fs::read_to_string(&binary)?, "built");
        assert_eq!(std::fs::metadata(&binary)?.modified()?, written);
        assert_eq!(std::fs::read_dir(&root)?.count(), 1);
        std::fs::remove_dir_all(&root)
    }

    #[test]
    fn a_glob_names_each_matching_file() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("dev-binary-glob-{}", std::process::id()));
        std::fs::create_dir_all(root.join("target/build/a1/out"))?;
        std::fs::write(root.join("target/build/a1/out/host.exe"), "")?;
        std::fs::write(root.join("target/build/a1/out/host.pdb"), "")?;
        let found = named_files(&root, "target/**/host.exe");
        std::fs::remove_dir_all(&root)?;
        assert_eq!(found, ["target/build/a1/out/host.exe"]);
        assert_eq!(named_files(&root, "host.exe"), ["host.exe"]);
        Ok(())
    }
}
