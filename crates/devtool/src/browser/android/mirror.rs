//! The extension's folders on the device. A mirror folder is kept in line with the build output:
//! only the files whose bytes changed cross the cable, the manifest last, so a half-written mirror
//! never names a file that hasn't landed. Each install is a fresh copy of the mirror at a path no
//! install used before, since Firefox keeps serving what it first read from a path. Each session
//! starts from an empty folder, so nothing stale outlives it.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use dev_hot::extension::refresh::MANIFEST_FILE;
use tokio::sync::Mutex;

use crate::browser::android::adb::{quoted, Adb};
use crate::browser::android::ownership::explain;
use crate::browser::android::tar::{archive, TarFile};
use crate::error::Result;
use crate::launcher::build::snapshot;

/// The one folder adb's shell can write and Firefox can read.
const DEVICE_ROOT: &str = "/data/local/tmp/devtool";
const MIRROR_FOLDER: &str = "mirror";
const INSTALL_FOLDER_PREFIX: &str = "install-";

/// Each output file's content hash, by its path in the build.
type Hashes = BTreeMap<String, u64>;

/// What one sync does to the mirror.
#[derive(Debug, PartialEq, Eq)]
struct SyncPlan {
    /// Files whose bytes the mirror lacks, the manifest last.
    written: Vec<String>,
    /// Files the build no longer has.
    removed: Vec<String>,
}

fn plan_sync(mirrored: &Hashes, next: &Hashes) -> SyncPlan {
    let mut written: Vec<String> = next
        .iter()
        .filter(|(file, hash)| mirrored.get(*file) != Some(*hash))
        .map(|(file, _)| file.clone())
        .collect();
    // The listing is sorted, so a stable sort keeps every other file in order
    written.sort_by_key(|file| file == MANIFEST_FILE);
    let removed = mirrored
        .keys()
        .filter(|file| !next.contains_key(*file))
        .cloned()
        .collect();
    SyncPlan { written, removed }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// The device folder of one extension's files.
fn extension_root(gecko_id: &str) -> String {
    format!("{DEVICE_ROOT}/{gecko_id}")
}

/// The folder of the install made at `milliseconds` since the epoch.
fn install_folder(root: &str, milliseconds: u128) -> String {
    format!("{root}/{INSTALL_FOLDER_PREFIX}{milliseconds}")
}

#[derive(Debug, Default)]
struct MirrorState {
    /// The content hash of every file the mirror holds.
    mirrored: Hashes,
    /// The folder Firefox runs the extension from now.
    installed: Option<String>,
}

/// The extension's folders on the device.
#[derive(Debug)]
pub(super) struct DeviceMirror {
    adb: Adb,
    local_directory: PathBuf,
    root: String,
    state: Mutex<MirrorState>,
}

impl DeviceMirror {
    /// An empty device folder for the add-on `gecko_id`, filled from `local_directory`.
    pub(super) async fn create(adb: Adb, local_directory: PathBuf, gecko_id: &str) -> Result<Self> {
        let root = extension_root(gecko_id);
        let mirror = Self {
            adb,
            local_directory,
            root,
            state: Mutex::default(),
        };
        let command = format!("rm -rf {}", quoted(&mirror.root));
        let emptied = mirror.adb.shell(&command).await;
        mirror.explained(emptied).await?;
        Ok(mirror)
    }

    /// `outcome`, with a failure a root-owned folder causes told as such.
    async fn explained<T>(&self, outcome: Result<T>) -> Result<T> {
        match outcome {
            Ok(value) => Ok(value),
            Err(error) => Err(explain(&self.adb, DEVICE_ROOT, &self.root, error).await),
        }
    }

    fn mirror_folder(&self) -> String {
        format!("{}/{MIRROR_FOLDER}", self.root)
    }

    async fn sync(&self, state: &mut MirrorState) -> Result<()> {
        let files = snapshot(&self.local_directory)?;
        let next: Hashes = files
            .iter()
            .map(|(file, bytes)| (file.clone(), hash_bytes(bytes)))
            .collect();
        let SyncPlan { written, removed } = plan_sync(&state.mirrored, &next);
        let mirror = self.mirror_folder();
        if !removed.is_empty() {
            let paths: Vec<String> = removed.iter().map(|file| quoted(file)).collect();
            let command = format!("cd {} && rm -f {}", quoted(&mirror), paths.join(" "));
            self.adb.shell(&command).await?;
        }
        if !written.is_empty() {
            let entries: Vec<TarFile<'_>> = written
                .iter()
                .filter_map(|path| {
                    let bytes = files.get(path)?;
                    Some(TarFile { path, bytes })
                })
                .collect();
            self.adb.extract(&mirror, &archive(&entries)?).await?;
        }
        state.mirrored = next;
        Ok(())
    }

    /// Brings the mirror in line with the build and copies it to a folder no install used, which
    /// it returns. Every install after it goes through here, one at a time.
    pub(super) async fn stage_install(&self) -> Result<String> {
        let staged = self.copy_to_new_folder().await;
        self.explained(staged).await
    }

    async fn copy_to_new_folder(&self) -> Result<String> {
        let mut state = self.state.lock().await;
        self.sync(&mut state).await?;
        let milliseconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let folder = install_folder(&self.root, milliseconds);
        let command = format!(
            "cp -r {} {}",
            quoted(&self.mirror_folder()),
            quoted(&folder)
        );
        self.adb.shell(&command).await?;
        Ok(folder)
    }

    /// Brings the folder Firefox runs the extension from in line with the build, so pages it loads
    /// after a swap read the new files without an install.
    pub(super) async fn update_installed(&self) -> Result<()> {
        let updated = self.copy_over_installed().await;
        self.explained(updated).await
    }

    async fn copy_over_installed(&self) -> Result<()> {
        let mut state = self.state.lock().await;
        self.sync(&mut state).await?;
        let Some(installed) = &state.installed else {
            return Ok(());
        };
        let command = format!(
            "cp -r {}/. {}",
            quoted(&self.mirror_folder()),
            quoted(installed)
        );
        self.adb.shell(&command).await?;
        Ok(())
    }

    /// Records that Firefox now runs the extension from `folder` and deletes the one it ran
    /// before.
    pub(super) async fn installed(&self, folder: String) -> Result<()> {
        let previous = self.state.lock().await.installed.replace(folder);
        let Some(previous) = previous else {
            return Ok(());
        };
        let command = format!("rm -rf {}", quoted(&previous));
        let deleted = self.adb.shell(&command).await;
        self.explained(deleted).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::browser::android::mirror::*;

    fn hashes(entries: &[(&str, u64)]) -> Hashes {
        entries
            .iter()
            .map(|(file, hash)| ((*file).to_owned(), *hash))
            .collect()
    }

    #[test]
    fn only_changed_files_are_written_with_the_manifest_last() {
        let mirrored = hashes(&[("a.js", 1), ("gone.js", 1), ("manifest.json", 1)]);
        let next = hashes(&[
            ("a.js", 2),
            ("content/x.js", 1),
            ("manifest.json", 2),
            ("z.css", 1),
        ]);
        assert_eq!(
            plan_sync(&mirrored, &next),
            SyncPlan {
                written: ["a.js", "content/x.js", "z.css", "manifest.json"]
                    .map(str::to_owned)
                    .to_vec(),
                removed: vec!["gone.js".to_owned()],
            }
        );
        let unchanged = plan_sync(&next, &next);
        assert!(unchanged.written.is_empty() && unchanged.removed.is_empty());
    }

    #[test]
    fn every_install_gets_its_own_folder_under_the_add_on() {
        let root = extension_root("a@b.c");
        assert_eq!(root, "/data/local/tmp/devtool/a@b.c");
        assert_eq!(
            install_folder(&root, 42),
            "/data/local/tmp/devtool/a@b.c/install-42"
        );
        assert_ne!(install_folder(&root, 1), install_folder(&root, 2));
    }

    #[test]
    fn equal_bytes_hash_alike() {
        assert_eq!(hash_bytes(b"x"), hash_bytes(b"x"));
        assert_ne!(hash_bytes(b"x"), hash_bytes(b"y"));
    }
}
