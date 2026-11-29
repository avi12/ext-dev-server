//! Folders a rooted adb session (`adb root`) leaves under the device folder. They belong to root,
//! so the shell the dev server runs as can no longer push into them or delete them.

use crate::browser::android::adb::{quoted, Adb};
use crate::error::Error;

/// The topmost root-owned folders in `listing` that are in the way of the add-on folder `root`:
/// the device folder itself, or anything at or under `root`. Another add-on's folders aren't.
fn blocking_folders<'listing>(
    listing: &'listing str,
    device_root: &str,
    root: &str,
) -> Vec<&'listing str> {
    let inside = format!("{root}/");
    listing
        .lines()
        .map(str::trim)
        .filter(|folder| *folder == device_root || *folder == root || folder.starts_with(&inside))
        .collect()
}

/// What to tell the user about `folders`, with the commands that remove them. They are separate
/// so each runs in any shell.
fn removal_message(serial: &str, folders: &[&str], cause: &str) -> String {
    let quoted_folders: Vec<String> = folders.iter().map(|folder| quoted(folder)).collect();
    format!(
        "owned by root on {serial}, left by a rooted adb session, so the dev server can't change it: \
         {names}\nRemove it with these commands, then start again:\n  adb -s {serial} root\n  \
         adb -s {serial} shell \"rm -rf {targets}\"\n  adb -s {serial} unroot\n({cause})",
        names = folders.join(", "),
        targets = quoted_folders.join(" ")
    )
}

/// A failed device command's error, replaced by the removal commands when a root-owned folder is
/// what blocks the add-on folder `root`.
pub(super) async fn explain(adb: &Adb, device_root: &str, root: &str, error: Error) -> Error {
    if !matches!(error, Error::Process(_)) {
        return error;
    }
    // `find` fails on a folder it can't enter, after listing it
    let command = format!(
        "find {} -type d -user root -prune 2>/dev/null || true",
        quoted(device_root)
    );
    let Ok(listing) = adb.shell(&command).await else {
        return error;
    };
    let folders = blocking_folders(&listing, device_root, root);
    if folders.is_empty() {
        return error;
    }
    Error::Device(removal_message(adb.serial(), &folders, &error.to_string()))
}

#[cfg(test)]
mod tests {
    use crate::browser::android::ownership::*;

    #[test]
    fn only_folders_in_the_way_of_the_add_on_block_it() {
        let listing = "/d/a@b/mirror\r\n/d/a@b.c/mirror\n/d/a@b\n";
        assert_eq!(
            blocking_folders(listing, "/d", "/d/a@b"),
            ["/d/a@b/mirror", "/d/a@b"]
        );
        assert_eq!(blocking_folders("/d\n", "/d", "/d/a@b"), ["/d"]);
        assert_eq!(
            blocking_folders("/d/other\n", "/d", "/d/a@b"),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn the_message_names_each_folder_and_the_command_removing_it() {
        let message = removal_message("emulator-1", &["/d/a/mirror", "/d/a/install-1"], "denied");
        assert!(message.contains("/d/a/mirror, /d/a/install-1"));
        assert!(
            message.contains("adb -s emulator-1 shell \"rm -rf '/d/a/mirror' '/d/a/install-1'\"")
        );
        assert!(message.ends_with("(denied)"));
    }
}
