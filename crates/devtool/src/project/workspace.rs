//! Monorepos: one package picked out of the workspaces the root `package.json` lists.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use dev_hot::types::RelPath;

use crate::error::{Error, Result};

const PACKAGE_FILE: &str = "package.json";
/// A workspace pattern that names every folder directly inside one, e.g. `packages/*`.
const EVERY_FOLDER_SUFFIX: &str = "/*";
const WORKSPACE_FILES: [&str; 2] = [PACKAGE_FILE, "bun.lock"];
/// Top-level folders no package's build reads from.
const UNSHARED_FOLDERS: [&str; 4] = ["node_modules", "user-profiles", "target", "dist"];

#[derive(Deserialize)]
struct WorkspaceManifest {
    #[serde(default)]
    workspaces: Vec<String>,
}

/// Where the package called `name` would be under each workspace pattern, in the listed order.
fn candidates(workspace_root: &Path, patterns: &[String], name: &str) -> Vec<PathBuf> {
    patterns
        .iter()
        .filter_map(|pattern| {
            let pattern = pattern.trim_start_matches("./");
            match pattern.strip_suffix(EVERY_FOLDER_SUFFIX) {
                Some(parent) => Some(workspace_root.join(parent).join(name)),
                None => pattern
                    .rsplit('/')
                    .next()
                    .filter(|last| *last == name)
                    .map(|_last| workspace_root.join(pattern)),
            }
        })
        .collect()
}

/// The folder of the workspace package called `name` (its folder's name), under the monorepo at
/// `workspace_root`.
pub fn package_root(workspace_root: &Path, name: &str) -> Result<PathBuf> {
    let text = std::fs::read_to_string(workspace_root.join(PACKAGE_FILE))?;
    let WorkspaceManifest { workspaces } = serde_json::from_str(&text)?;
    candidates(workspace_root, &workspaces, name)
        .into_iter()
        .find(|folder| folder.join(PACKAGE_FILE).is_file())
        .ok_or_else(|| {
            Error::Config(format!(
                "no workspace package \"{name}\" under {} (workspaces: {})",
                workspace_root.display(),
                workspaces.join(", ")
            ))
        })
}

/// What a package's build may read outside its own folder: the workspace's top-level folders other
/// than the ones holding packages, and its manifest and lockfile, relative to the package.
pub fn shared_workspace_paths(workspace_root: &Path, package_root: &Path) -> Result<Vec<RelPath>> {
    let Ok(inside) = package_root.strip_prefix(workspace_root) else {
        return Ok(Vec::new());
    };
    let to_workspace = "../".repeat(inside.components().count());
    let package_parent = inside
        .components()
        .next()
        .map(|first| first.as_os_str().to_owned());
    let folders = std::fs::read_dir(workspace_root)?
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name())
        .filter(|name| Some(name) != package_parent.as_ref())
        .filter_map(|name| name.to_str().map(str::to_owned))
        .filter(|name| is_shared_folder(name));
    Ok(folders
        .chain(WORKSPACE_FILES.map(str::to_owned))
        .map(|name| RelPath::new(format!("{to_workspace}{name}")))
        .collect())
}

fn is_shared_folder(name: &str) -> bool {
    !name.starts_with('.') && !UNSHARED_FOLDERS.contains(&name)
}

#[cfg(test)]
mod tests {
    use crate::project::workspace::*;

    #[test]
    fn a_package_is_found_under_a_folder_pattern_or_an_exact_one() {
        let patterns = ["packages/*".to_owned(), "./tools/dark".to_owned()];
        assert_eq!(
            candidates(Path::new("/m"), &patterns, "dark"),
            [Path::new("/m/packages/dark"), Path::new("/m/tools/dark")]
        );
        assert_eq!(
            candidates(Path::new("/m"), &patterns, "light"),
            [Path::new("/m/packages/light")]
        );
    }

    #[test]
    fn a_package_also_watches_the_shared_workspace_folders() -> Result<()> {
        let root = std::env::temp_dir().join(format!("dev-workspace-{}", std::process::id()));
        for folder in ["packages/dark", "shared", "node_modules", ".git"] {
            std::fs::create_dir_all(root.join(folder))?;
        }
        let mut watched = shared_workspace_paths(&root, &root.join("packages/dark"))?;
        std::fs::remove_dir_all(&root)?;
        watched.sort();
        let expected = ["../../bun.lock", "../../package.json", "../../shared"].map(RelPath::new);
        assert_eq!(watched, expected);
        Ok(())
    }
}
