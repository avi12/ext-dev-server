//! Which content scripts belong in a frame, decided the way the browser decides it: the manifest
//! entry's match patterns, its exclusions and globs, `all_frames`, `match_about_blank`, and the host
//! access the extension holds right now (granted and withheld host permissions included).

use serde::Deserialize;

const SCHEME_SEPARATOR: &str = "://";
const SUBDOMAIN_WILDCARD: &str = "*.";
const WILDCARD: char = '*';
const SINGLE_WILDCARD: char = '?';
const ALL_URLS: &str = "<all_urls>";
/// What `*` stands for in a pattern's scheme.
const WILDCARD_SCHEMES: [&str; 2] = ["http", "https"];
const ABOUT_BLANK: &str = "about:blank";
const ABOUT_SRCDOC: &str = "about:srcdoc";
const MAIN_WORLD: &str = "MAIN";

/// The world a content script runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum World {
    /// The extension's own world, with its extension APIs.
    #[default]
    Isolated,
    /// The page's own world.
    Main,
}

/// One `content_scripts` entry of a manifest, or one content script the extension registered at
/// runtime, as `scripting.getRegisteredContentScripts()` reports it (in camel case).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Deserialize)]
#[serde(default)]
pub struct ContentScriptEntry {
    /// The pages it runs on.
    pub matches: Vec<String>,
    /// The pages it never runs on.
    #[serde(alias = "excludeMatches")]
    pub exclude_matches: Vec<String>,
    /// Further pages it runs on, as `*` and `?` globs over the whole URL.
    pub include_globs: Vec<String>,
    /// Further pages it never runs on.
    pub exclude_globs: Vec<String>,
    /// Whether it runs in child frames too.
    #[serde(rename = "all_frames", alias = "allFrames")]
    pub is_all_frames: bool,
    /// Whether `about:blank` and `about:srcdoc` frames take their parent's URL.
    #[serde(
        rename = "match_about_blank",
        alias = "matchOriginAsFallback",
        alias = "match_origin_as_fallback"
    )]
    pub should_match_about_blank: bool,
    /// The world it runs in.
    #[serde(deserialize_with = "world_or_isolated")]
    pub world: World,
    /// Its scripts, in order.
    #[serde(rename = "js")]
    pub scripts: Vec<String>,
    /// Its stylesheets, in order.
    pub css: Vec<String>,
}

fn world_or_isolated<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<World, D::Error> {
    let name = Option::<String>::deserialize(deserializer)?;
    let is_main = name.as_deref() == Some(MAIN_WORLD);
    Ok(if is_main {
        World::Main
    } else {
        World::Isolated
    })
}

/// One frame, as the browser reports it.
#[derive(Debug, Clone, Copy)]
pub struct FrameUrl<'frame> {
    /// The document's URL.
    pub url: &'frame str,
    /// The nearest ancestor with a real URL, for `about:` frames.
    pub parent_url: Option<&'frame str>,
    /// Whether it is the tab's top frame.
    pub is_top: bool,
}

impl ContentScriptEntry {
    /// The URL this entry is matched against in `frame` when its patterns and globs take it: the
    /// frame's own, or its parent's for an `about:` frame.
    fn matched_url<'frame>(&self, frame: FrameUrl<'frame>) -> Option<&'frame str> {
        if !(frame.is_top || self.is_all_frames) {
            return None;
        }
        let is_about = frame.url == ABOUT_BLANK || frame.url == ABOUT_SRCDOC;
        let url = match (is_about, self.should_match_about_blank, frame.parent_url) {
            (false, _, _) => frame.url,
            (true, true, Some(parent)) => parent,
            (true, _, _) => return None,
        };
        // A manifest entry needs its matches and, when it has any, its include globs
        let is_matched = self
            .matches
            .iter()
            .any(|pattern| is_pattern_match(pattern, url))
            && (self.include_globs.is_empty()
                || self
                    .include_globs
                    .iter()
                    .any(|glob| is_full_glob_match(glob, url)));
        let is_excluded = self
            .exclude_matches
            .iter()
            .any(|pattern| is_pattern_match(pattern, url))
            || self
                .exclude_globs
                .iter()
                .any(|glob| is_full_glob_match(glob, url));
        (is_matched && !is_excluded).then_some(url)
    }

    /// Whether this entry runs in `frame`, given the host patterns the extension may access.
    pub fn is_for(&self, frame: FrameUrl<'_>, access: &HostAccess) -> bool {
        self.matched_url(frame)
            .is_some_and(|url| access.allows(url))
    }

    /// Whether this entry's own patterns take `frame`, whatever host access the extension holds.
    pub fn is_on(&self, frame: FrameUrl<'_>) -> bool {
        self.matched_url(frame).is_some()
    }
}

/// The host patterns an extension may access right now: its granted host permissions and the
/// content script matches the user hasn't withheld, as `permissions.getAll()` reports them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct HostAccess {
    /// The match patterns.
    #[serde(default)]
    pub origins: Vec<String>,
}

impl HostAccess {
    /// Whether the extension may run scripts on `url`.
    pub fn allows(&self, url: &str) -> bool {
        self.origins
            .iter()
            .any(|pattern| is_pattern_match(pattern, url))
    }
}

fn split_url(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.split_once(SCHEME_SEPARATOR)?;
    let path_start = rest.find('/').unwrap_or(rest.len());
    let (host, path) = rest.split_at_checked(path_start)?;
    Some((scheme, host, path))
}

/// `*` matches any run of characters, `?` (in globs alone) any one.
fn is_glob_match(pattern: &str, text: &str, is_single_wildcard_on: bool) -> bool {
    let mut pattern_chars = pattern.chars();
    let Some(first) = pattern_chars.next() else {
        return text.is_empty();
    };
    let rest = pattern_chars.as_str();
    let is_wildcard = first == WILDCARD;
    if is_wildcard {
        return text
            .char_indices()
            .map(|(start, _)| start)
            .chain(std::iter::once(text.len()))
            .any(|start| {
                text.get(start..)
                    .is_some_and(|suffix| is_glob_match(rest, suffix, is_single_wildcard_on))
            });
    }
    let mut text_chars = text.chars();
    let Some(next) = text_chars.next() else {
        return false;
    };
    let is_same = next == first || (is_single_wildcard_on && first == SINGLE_WILDCARD);
    is_same && is_glob_match(rest, text_chars.as_str(), is_single_wildcard_on)
}

fn is_full_glob_match(glob: &str, url: &str) -> bool {
    is_glob_match(glob, url, true)
}

fn is_host_match(pattern: &str, host: &str) -> bool {
    // A pattern without a port matches every port
    let host = host.split(':').next().unwrap_or(host);
    let Some(domain) = pattern.strip_prefix(SUBDOMAIN_WILDCARD) else {
        return pattern == "*" || pattern == host;
    };
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|subdomain| subdomain.ends_with('.'))
}

/// A `WebExtension` match pattern against a page URL.
pub fn is_pattern_match(pattern: &str, url: &str) -> bool {
    let Some((url_scheme, url_host, url_path)) = split_url(url) else {
        return false;
    };
    let is_every_url = pattern == ALL_URLS;
    if is_every_url {
        return true;
    }
    let Some((scheme, host, path)) = split_url(pattern) else {
        return false;
    };
    let url_path = url_path.split('#').next().unwrap_or_default();
    let is_any_scheme = scheme == "*";
    let is_scheme_match = if is_any_scheme {
        WILDCARD_SCHEMES.contains(&url_scheme)
    } else {
        scheme == url_scheme
    };
    is_scheme_match && is_host_match(host, url_host) && is_glob_match(path, url_path, false)
}

#[cfg(test)]
mod tests {
    use crate::extension::content_scripts::*;

    const TOP: FrameUrl<'static> = FrameUrl {
        url: "https://www.youtube.com/watch?v=1",
        parent_url: None,
        is_top: true,
    };

    fn entry() -> ContentScriptEntry {
        ContentScriptEntry {
            matches: vec!["https://www.youtube.com/*".to_owned()],
            ..ContentScriptEntry::default()
        }
    }

    fn access(origins: &[&str]) -> HostAccess {
        HostAccess {
            origins: origins.iter().map(|&origin| origin.to_owned()).collect(),
        }
    }

    #[test]
    fn patterns_match_as_the_browser_matches_them() {
        assert!(is_pattern_match(
            "https://www.youtube.com/*",
            "https://www.youtube.com/watch?v=1#t"
        ));
        assert!(is_pattern_match(
            "*://*.youtube.com/*",
            "http://music.youtube.com:8080/"
        ));
        assert!(!is_pattern_match(
            "*://*.youtube.com/*",
            "ftp://www.youtube.com/"
        ));
        assert!(!is_pattern_match(
            "https://www.youtube.com/*",
            "https://example.com/https://www.youtube.com/"
        ));
        assert!(is_pattern_match(ALL_URLS, "https://example.com/"));
    }

    #[test]
    fn exclusions_and_globs_narrow_the_matches() {
        let narrowed = ContentScriptEntry {
            exclude_matches: vec!["https://www.youtube.com/shorts/*".to_owned()],
            exclude_globs: vec!["*?v=2*".to_owned()],
            ..entry()
        };
        let granted = access(&["https://www.youtube.com/*"]);
        assert!(narrowed.is_for(TOP, &granted));
        let shorts = FrameUrl {
            url: "https://www.youtube.com/shorts/a",
            ..TOP
        };
        assert!(!narrowed.is_for(shorts, &granted));
        let second = FrameUrl {
            url: "https://www.youtube.com/watch?v=2",
            ..TOP
        };
        assert!(!narrowed.is_for(second, &granted));
    }

    #[test]
    fn child_frames_need_all_frames_and_about_blank_needs_its_parent() {
        let child = FrameUrl {
            is_top: false,
            ..TOP
        };
        let granted = access(&["https://www.youtube.com/*"]);
        assert!(!entry().is_for(child, &granted));
        let everywhere = ContentScriptEntry {
            is_all_frames: true,
            should_match_about_blank: true,
            ..entry()
        };
        assert!(everywhere.is_for(child, &granted));
        let blank = FrameUrl {
            url: ABOUT_BLANK,
            parent_url: Some(TOP.url),
            is_top: false,
        };
        assert!(everywhere.is_for(blank, &granted));
        assert!(!entry().is_for(blank, &granted));
    }

    #[test]
    fn withheld_host_access_keeps_a_matching_entry_out() {
        assert!(!entry().is_for(TOP, &access(&["https://music.youtube.com/*"])));
    }

    #[test]
    fn a_registered_script_reads_in_camel_case() -> serde_json::Result<()> {
        let registered: ContentScriptEntry = serde_json::from_str(
            r#"{"id": "twitch", "matches": ["https://www.twitch.tv/*"], "excludeMatches": ["https://www.twitch.tv/p/*"], "allFrames": true, "matchOriginAsFallback": true, "runAt": "document_start", "world": "MAIN", "js": ["content-scripts/twitch.js"], "css": ["content-scripts/twitch.css"], "persistAcrossSessions": false}"#,
        )?;
        assert_eq!(registered.exclude_matches, ["https://www.twitch.tv/p/*"]);
        assert!(registered.is_all_frames && registered.should_match_about_blank);
        assert_eq!(registered.world, World::Main);
        assert_eq!(registered.scripts, ["content-scripts/twitch.js"]);
        assert_eq!(registered.css, ["content-scripts/twitch.css"]);
        let excluded = FrameUrl {
            url: "https://www.twitch.tv/p/about",
            ..TOP
        };
        assert!(!registered.is_on(excluded));
        Ok(())
    }

    #[test]
    fn the_world_defaults_to_the_isolated_one() -> serde_json::Result<()> {
        let parsed: Vec<ContentScriptEntry> = serde_json::from_str(
            r#"[{"js": ["a.js"]}, {"world": "MAIN"}, {"world": "ISOLATED"}]"#,
        )?;
        let worlds: Vec<World> = parsed.iter().map(|entry| entry.world).collect();
        assert_eq!(worlds, [World::Isolated, World::Main, World::Isolated]);
        Ok(())
    }
}
