//! `[[sidecars]]`: programs built beside the extension.

use serde::Deserialize;

/// As long as a rebuild waits, so a command never reads a half-written file.
const DEFAULT_SIDECAR_DEBOUNCE_MS: u64 = 800;

/// A program built beside the extension (`[[sidecars]]`): its own files, its own command, and what
/// the extension's background runs once the command succeeded.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct SidecarSettings {
    /// Names it in the log.
    pub name: String,
    /// Files and folders, relative to the project root, whose edits rerun the command; `*` matches
    /// within one path segment, `**` across them, `?` one character.
    pub watch: Vec<String>,
    /// The program and its arguments, run from the project root.
    pub command: Vec<String>,
    /// Files the command writes, relative to the project root or globs like `watch`, that a running
    /// program may be, such as a native messaging host: each is moved out of the command's way first and left in place
    /// as an unused copy, so the next connection starts what the command built.
    #[serde(default)]
    pub binaries: Vec<String>,
    /// Whether a project without the watched files (a submodule public clones lack, say) skips it
    /// silently.
    #[serde(default, rename = "optional")]
    pub is_optional: bool,
    /// JavaScript evaluated in the extension's background once the command succeeded, such as
    /// reconnecting to the program it started.
    #[serde(default)]
    pub after: Option<String>,
    /// How long the edits have to settle before the command runs, in milliseconds.
    #[serde(default = "default_sidecar_debounce")]
    pub debounce_ms: u64,
}

const fn default_sidecar_debounce() -> u64 {
    DEFAULT_SIDECAR_DEBOUNCE_MS
}

#[cfg(test)]
mod tests {
    use crate::error::{Error, Result};
    use crate::project::sidecar::*;
    use crate::project::Project;

    #[test]
    fn sidecars_are_read_with_their_defaults() -> Result<()> {
        let text = r#"
            [[sidecars]]
            name = "companion"
            watch = ["companion/src", "companion/**/*.rs"]
            command = ["bun", "run", "journeys"]
            optional = true
            after = "globalThis.reconnect?.()"
            binaries = ["companion/target/release/companion.exe"]

            [[sidecars]]
            name = "plain"
            watch = ["native"]
            command = ["cargo", "build"]
        "#;
        let project: Project =
            toml::from_str(text).map_err(|error| Error::Config(error.to_string()))?;
        let [companion, plain] = project.sidecars.as_slice() else {
            return Err(Error::Config("two sidecars".to_owned()));
        };
        assert_eq!(companion.command, ["bun", "run", "journeys"]);
        assert!(companion.is_optional);
        assert_eq!(
            companion.binaries,
            ["companion/target/release/companion.exe"]
        );
        assert_eq!(plain.binaries, Vec::<String>::new());
        assert_eq!(companion.after.as_deref(), Some("globalThis.reconnect?.()"));
        assert!(!plain.is_optional);
        assert_eq!(plain.after, None);
        assert_eq!(plain.debounce_ms, DEFAULT_SIDECAR_DEBOUNCE_MS);
        assert_eq!(Project::default().sidecars, []);
        let misspelled = "[[sidecars]]
name = \"x\"
watch = []
command = []
run-after = \"\"";
        assert!(toml::from_str::<Project>(misspelled).is_err());
        let nameless = "[[sidecars]]
watch = []
command = []";
        assert!(toml::from_str::<Project>(nameless).is_err());
        Ok(())
    }
}
