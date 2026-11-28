//! The names the library and the dev server agree on, private to one dev session and one browser
//! process, so a signal never reaches another browser or another session's library.

/// Every staged copy of the library starts with this.
pub const STAGED_PREFIX: &str = "theme-native-";
const LIBRARY_EXTENSION: &str = ".dll";
const EVENT_NAMESPACE: &str = r"Local\ext-dev-server-theme-";

/// What the dev server asks of the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// Repaint the browser's frames with the theme it now holds.
    Repaint,
    /// Stop and unload.
    Unload,
}

impl Signal {
    const fn suffix(self) -> &'static str {
        match self {
            Self::Repaint => "repaint",
            Self::Unload => "unload",
        }
    }
}

/// A staged copy's file name: a mapped library locks its file, so every load gets its own copy,
/// named after the session (letters and digits) and a timestamp.
pub fn staged_file_name(session: &str, stamp: u128) -> String {
    format!("{STAGED_PREFIX}{session}-{stamp}{LIBRARY_EXTENSION}")
}

/// The session a staged copy belongs to, read off its file name; none for any other file.
pub fn session_of(file_name: &str) -> Option<&str> {
    let is_library_file = file_name
        .get(file_name.len().checked_sub(LIBRARY_EXTENSION.len())?..)?
        .eq_ignore_ascii_case(LIBRARY_EXTENSION);
    if !is_library_file {
        return None;
    }
    let stem = file_name.get(..file_name.len() - LIBRARY_EXTENSION.len())?;
    let (session, stamp) = stem.strip_prefix(STAGED_PREFIX)?.rsplit_once('-')?;
    let is_session = !session.is_empty()
        && session
            .chars()
            .all(|character| character.is_ascii_alphanumeric());
    let is_stamp = !stamp.is_empty() && stamp.chars().all(|character| character.is_ascii_digit());
    (is_session && is_stamp).then_some(session)
}

/// The event behind `signal` for the library of `session` loaded in process `pid`.
pub fn event_name(session: &str, pid: u32, signal: Signal) -> String {
    format!("{EVENT_NAMESPACE}{session}-{pid}-{}", signal.suffix())
}

/// `text` as a null-terminated UTF-16 string, as Windows takes it.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use crate::names::*;

    const STAMP: u128 = 42;
    const FIRST_PROCESS_ID: u32 = 7;
    const OTHER_PROCESS_ID: u32 = 8;

    #[test]
    fn a_staged_copy_names_its_session_and_nothing_else_does() {
        let file = staged_file_name("a1b2", STAMP);
        assert_eq!(file, "theme-native-a1b2-42.dll");
        assert_eq!(session_of(&file), Some("a1b2"));
        assert_eq!(session_of("theme-native-a1b2-42.DLL"), Some("a1b2"));
        for other in [
            "theme_native.dll",
            "theme-native--42.dll",
            "theme-native-a-b-x.dll",
            "theme-native-a1b2-42.exe",
            "msedge.dll",
        ] {
            assert_eq!(session_of(other), None, "{other}");
        }
    }

    #[test]
    fn events_are_private_to_a_session_and_a_process() {
        let repaint = event_name("a1b2", FIRST_PROCESS_ID, Signal::Repaint);
        assert_eq!(repaint, r"Local\ext-dev-server-theme-a1b2-7-repaint");
        assert_ne!(
            repaint,
            event_name("a1b2", OTHER_PROCESS_ID, Signal::Repaint)
        );
        assert_ne!(
            repaint,
            event_name("c3d4", FIRST_PROCESS_ID, Signal::Repaint)
        );
    }
}
