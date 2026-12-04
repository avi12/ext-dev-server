//! Which files a sidecar's `watch` entries name.

const ANY_CHARACTERS: char = '*';
const ANY_CHARACTER: char = '?';
const ANY_SEGMENTS: &str = "**";
const SEPARATOR: char = '/';

/// The part of a watch entry before its first wildcard segment: the folder (or file) to watch.
pub(super) fn watch_root(entry: &str) -> &str {
    let Some(wildcard) = entry.find([ANY_CHARACTERS, ANY_CHARACTER]) else {
        return entry;
    };
    let literal = entry.get(..wildcard).unwrap_or_default();
    literal
        .rfind(SEPARATOR)
        .and_then(|end| literal.get(..end))
        .unwrap_or_default()
}

/// `*` matches within one path segment, `**/` any number of whole segments, `**` anything, `?` one
/// character of a segment.
pub(super) fn is_glob_match(pattern: &str, path: &str) -> bool {
    if let Some(rest) = pattern.strip_prefix(ANY_SEGMENTS) {
        if let Some(after_segments) = rest.strip_prefix(SEPARATOR) {
            return is_glob_match(after_segments, path)
                || path
                    .split_once(SEPARATOR)
                    .is_some_and(|(_, below)| is_glob_match(pattern, below));
        }
        return path
            .char_indices()
            .map(|(start, _)| start)
            .chain(std::iter::once(path.len()))
            .any(|start| {
                path.get(start..)
                    .is_some_and(|tail| is_glob_match(rest, tail))
            });
    }
    let mut pattern_chars = pattern.chars();
    let Some(first) = pattern_chars.next() else {
        return path.is_empty();
    };
    let rest = pattern_chars.as_str();
    let is_wildcard = first == ANY_CHARACTERS;
    if is_wildcard {
        let segment_end = path.find(SEPARATOR).unwrap_or(path.len());
        return path
            .char_indices()
            .map(|(start, _)| start)
            .chain(std::iter::once(path.len()))
            .take_while(|&start| start <= segment_end)
            .any(|start| {
                path.get(start..)
                    .is_some_and(|tail| is_glob_match(rest, tail))
            });
    }
    let mut path_chars = path.chars();
    let Some(next) = path_chars.next() else {
        return false;
    };
    let is_same = next == first || (first == ANY_CHARACTER && next != SEPARATOR);
    is_same && is_glob_match(rest, path_chars.as_str())
}

/// Whether a changed `path` (project-relative) is one of `entries`: the entry itself or a file
/// below it, or a match of its glob.
pub(super) fn is_watched(entries: &[String], path: &str) -> bool {
    entries.iter().any(|entry| {
        let is_glob = watch_root(entry) != entry;
        if is_glob {
            return is_glob_match(entry, path);
        }
        path == entry
            || path
                .strip_prefix(entry.as_str())
                .is_some_and(|below| below.starts_with(SEPARATOR))
    })
}

#[cfg(test)]
mod tests {
    use crate::launcher::sidecar::glob::*;

    #[test]
    fn globs_match_within_and_across_segments() {
        assert!(is_glob_match("companion/**/*.rs", "companion/src/main.rs"));
        assert!(is_glob_match("companion/**/*.rs", "companion/main.rs"));
        assert!(!is_glob_match("companion/*.rs", "companion/src/main.rs"));
        assert!(is_glob_match("companion/src/?.rs", "companion/src/a.rs"));
        assert!(!is_glob_match("companion/**/*.rs", "companion/src/main.ts"));
        assert_eq!(watch_root("companion/**/*.rs"), "companion");
        assert_eq!(watch_root("*.toml"), "");
        assert_eq!(watch_root("companion/src"), "companion/src");
    }

    #[test]
    fn a_plain_entry_takes_itself_and_what_is_below_it() {
        let entries = ["companion".to_owned(), "native/**/*.cs".to_owned()];
        assert!(is_watched(&entries, "companion"));
        assert!(is_watched(&entries, "companion/src/main.rs"));
        assert!(!is_watched(&entries, "companion-docs/readme.md"));
        assert!(is_watched(&entries, "native/host/program.cs"));
        assert!(!is_watched(&entries, "native/host/program.json"));
    }
}
