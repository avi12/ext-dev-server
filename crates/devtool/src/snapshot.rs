//! A folder's files by a fingerprint of their bytes, and which of them differ between two
//! snapshots. Build tools rewrite every output on each build, often identically, so modified
//! times can't tell a real change from a rewrite; a fingerprint can, at 16 bytes a file instead of
//! the file.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use dev_hot::changes::BROWSER_METADATA_FOLDER;
use rayon::prelude::*;
use xxhash_rust::xxh3::xxh3_128;

use crate::error::Result;

/// A file's bytes, hashed: equal fingerprints mean equal bytes for any file a build writes.
pub(crate) type Fingerprint = u128;

/// Each file's fingerprint by its path in the folder, written as a manifest names it.
pub(crate) type Snapshot = BTreeMap<String, Fingerprint>;

pub(crate) fn fingerprint(bytes: &[u8]) -> Fingerprint {
    xxh3_128(bytes)
}

/// `path` under `directory`, with `/` between folders whatever the platform.
pub(crate) fn relative_name(path: &Path, directory: &Path) -> String {
    let relative = path.strip_prefix(directory).unwrap_or(path);
    relative.to_string_lossy().replace('\\', "/")
}

/// Every file under `directory` but the browser's own; a missing folder has none.
fn files_under(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        let entries = match std::fs::read_dir(next) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let is_folder = entry.file_type()?.is_dir();
            let is_browser_written = is_folder && entry.file_name() == BROWSER_METADATA_FOLDER;
            if is_browser_written {
                continue;
            }
            let list = if is_folder { &mut pending } else { &mut files };
            list.push(entry.path());
        }
    }
    Ok(files)
}

/// Every file under `directory` with its fingerprint. The files are read and hashed across all
/// cores, each one's bytes dropped as soon as they are hashed. Blocks: off the async runtime, use
/// [`snapshot_in_background`].
pub(crate) fn snapshot(directory: &Path) -> Result<Snapshot> {
    files_under(directory)?
        .into_par_iter()
        .map(|path| {
            let hashed = fingerprint(&std::fs::read(&path)?);
            Ok((relative_name(&path, directory), hashed))
        })
        .collect()
}

/// [`snapshot`] on a blocking thread, so the runtime goes on serving the browser meanwhile.
pub(crate) async fn snapshot_in_background(directory: PathBuf) -> Result<Snapshot> {
    let hashing = tokio::task::spawn_blocking(move || snapshot(&directory));
    hashing.await.map_err(std::io::Error::other)?
}

/// The bytes of each of `files`, named as in a snapshot of `directory`, read across all cores on
/// blocking threads.
pub(crate) async fn read_files(directory: PathBuf, files: Vec<String>) -> Result<Vec<Vec<u8>>> {
    let reading = tokio::task::spawn_blocking(move || {
        files
            .par_iter()
            .map(|file| Ok(std::fs::read(directory.join(file))?))
            .collect()
    });
    reading.await.map_err(std::io::Error::other)?
}

/// The files `after` no longer has.
pub(crate) fn removed_files(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let removed = before.keys().filter(|file| !after.contains_key(*file));
    removed.cloned().collect()
}

/// The files added, removed or rewritten with other bytes.
pub(crate) fn changed_files(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let written = after
        .iter()
        .filter(|(file, hashed)| before.get(*file) != Some(*hashed))
        .map(|(file, _hashed)| file.clone());
    removed_files(before, after)
        .into_iter()
        .chain(written)
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::snapshot::*;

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
        assert_eq!(removed_files(&first, &Snapshot::new()), ["nested/a.js"]);
        Ok(())
    }

    #[test]
    fn equal_bytes_fingerprint_alike() {
        assert_eq!(fingerprint(b"x"), fingerprint(b"x"));
        assert_ne!(fingerprint(b"x"), fingerprint(b"y"));
    }

    #[test]
    fn a_missing_folder_has_no_files() -> Result<()> {
        let missing = std::env::temp_dir().join("dev-snapshot-missing-folder");
        assert!(snapshot(&missing)?.is_empty());
        Ok(())
    }
}
