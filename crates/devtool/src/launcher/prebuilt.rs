//! `--extension`: an extension built elsewhere, as a folder or a zip. Nothing is built: a folder
//! is loaded as it is, a zip from a folder it is unpacked into, and a change to either is swapped
//! in like a rebuild.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dev_hot::continuity::swap::SwapSettings;
use dev_hot::extension::refresh::MANIFEST_FILE;
use rayon::prelude::*;
use zip::ZipArchive;

use crate::browser::Browser;
use crate::error::{Error, Result};
use crate::snapshot::{fingerprint, relative_name, snapshot};

/// `swap` for an extension built elsewhere, whose folder the dev server writes nothing into.
/// Firefox takes rebuilt messages into its own tables; elsewhere they are written beside the pages.
pub(super) fn without_writes(mut swap: Arc<SwapSettings>, browser: Browser) -> Arc<SwapSettings> {
    let is_written = swap.in_place.should_apply_locales && !browser.is_firefox();
    if is_written {
        tracing::warn!(
            "applying locales writes into the build, so it is off with --extension <folder>"
        );
        Arc::make_mut(&mut swap).in_place.should_apply_locales = false;
    }
    swap
}

/// A zip to be loaded from the folder `unpacked`.
#[derive(Debug, Clone)]
pub(crate) struct Archive {
    pub(crate) file: PathBuf,
    pub(crate) unpacked: PathBuf,
}

/// An extension built elsewhere.
#[derive(Debug, Clone)]
pub(crate) enum Prebuilt {
    Folder(PathBuf),
    Archive(Archive),
}

impl Prebuilt {
    /// What is at `path`; a zip is unpacked under `unpacked`. The dev server writes under
    /// `project_root`, which a folder holding it would take for changes of its own.
    pub(crate) fn find(path: &Path, unpacked: PathBuf, project_root: &Path) -> Result<Self> {
        let path = std::path::absolute(path)?;
        if path.is_file() {
            return Ok(Self::Archive(Archive {
                file: path,
                unpacked,
            }));
        }
        let is_extension = path.join(MANIFEST_FILE).is_file();
        if !is_extension {
            return Err(Error::Config(format!(
                "{} is neither a zip nor a folder with a {MANIFEST_FILE}",
                path.display()
            )));
        }
        let is_written_into = project_root.starts_with(&path);
        if is_written_into {
            return Err(Error::Config(
                "run the dev server from outside the extension's folder".to_owned(),
            ));
        }
        Ok(Self::Folder(path))
    }

    /// The folder the browser loads.
    pub(crate) fn directory(&self) -> &Path {
        match self {
            Self::Folder(folder) => folder,
            Self::Archive(archive) => &archive.unpacked,
        }
    }

    /// What is watched for changes.
    pub(crate) fn source(&self) -> &Path {
        match self {
            Self::Folder(folder) => folder,
            Self::Archive(archive) => &archive.file,
        }
    }

    /// Brings the loaded folder up to date with the source, a zip unpacked on a blocking thread.
    pub(crate) async fn refresh(&self) -> Result<()> {
        let Self::Archive(archive) = self else {
            return Ok(());
        };
        let archive = archive.clone();
        let unpacking = tokio::task::spawn_blocking(move || unpack(&archive));
        unpacking.await.map_err(std::io::Error::other)?
    }
}

fn unreadable(file: &Path, reason: impl std::fmt::Display) -> Error {
    Error::Build(format!("{} can't be unpacked: {reason}", file.display()))
}

/// The files of the zip, by their paths inside it. Directory entries and paths leading outside
/// the zip are left out.
fn entries(file: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut zip =
        ZipArchive::new(std::fs::File::open(file)?).map_err(|error| unreadable(file, error))?;
    let mut files = BTreeMap::new();
    for i_entry in 0..zip.len() {
        let mut entry = zip
            .by_index(i_entry)
            .map_err(|error| unreadable(file, error))?;
        let Some(path) = entry.enclosed_name().filter(|_| entry.is_file()) else {
            continue;
        };
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        files.insert(path, bytes);
    }
    Ok(files)
}

/// The folder holding the manifest: the zip's root, or the one folder everything was zipped in.
fn extension_root(files: &BTreeMap<PathBuf, Vec<u8>>) -> Option<PathBuf> {
    files
        .keys()
        .filter(|path| path.ends_with(MANIFEST_FILE))
        .filter_map(|path| path.parent())
        .min_by_key(|folder| folder.components().count())
        .map(Path::to_path_buf)
}

/// Writes the zip's extension into its folder, leaving unchanged files alone and removing those
/// the zip no longer has. The folder stays, so the browser goes on loading from it.
fn unpack(Archive { file, unpacked }: &Archive) -> Result<()> {
    let files = entries(file)?;
    let root = extension_root(&files)
        .ok_or_else(|| unreadable(file, format_args!("it holds no {MANIFEST_FILE}")))?;
    let mut stale = snapshot(unpacked)?;
    let changed: Vec<(&Path, &[u8])> = files
        .iter()
        .filter_map(|(path, bytes)| {
            let relative = path.strip_prefix(&root).ok()?;
            let name = relative_name(relative, Path::new(""));
            let is_unchanged = stale.remove(&name) == Some(fingerprint(bytes));
            (!is_unchanged).then_some((relative, bytes.as_slice()))
        })
        .collect();
    changed.into_par_iter().try_for_each(|(relative, bytes)| {
        let target = unpacked.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(target, bytes)
    })?;
    stale
        .into_par_iter()
        .try_for_each(|(name, _fingerprint)| std::fs::remove_file(unpacked.join(name)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    use crate::launcher::prebuilt::*;

    fn write_zip(file: &Path, entries: &[(&str, &str)]) -> Result<()> {
        let mut zip = ZipWriter::new(std::fs::File::create(file)?);
        for (name, text) in entries {
            zip.start_file(*name, SimpleFileOptions::default())
                .map_err(|error| unreadable(file, error))?;
            zip.write_all(text.as_bytes())?;
        }
        zip.finish().map_err(|error| unreadable(file, error))?;
        Ok(())
    }

    #[test]
    fn a_zip_of_one_folder_is_unpacked_without_it_and_stale_files_go() -> Result<()> {
        let root = std::env::temp_dir().join(format!("dev-unpack-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        let archive = Archive {
            file: root.join("a.zip"),
            unpacked: root.join("out"),
        };
        write_zip(
            &archive.file,
            &[("ext/manifest.json", "{}"), ("ext/js/old.js", "1")],
        )?;
        unpack(&archive)?;
        write_zip(
            &archive.file,
            &[("ext/manifest.json", "{}"), ("ext/new.js", "2")],
        )?;
        unpack(&archive)?;
        let files: Vec<String> = snapshot(&archive.unpacked)?.into_keys().collect();
        std::fs::remove_dir_all(&root)?;
        assert_eq!(files, ["manifest.json", "new.js"]);
        Ok(())
    }
}
