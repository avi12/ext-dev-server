//! What the extension reaches: host permissions withheld or given back, and content scripts
//! added, which are registered since the browser lists the manifest's once.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A match pattern covering every host.
const EVERY_URL: &str = "<all_urls>";
const EVERY_HOST: &str = "*";
const SUBDOMAIN_PREFIX: &str = "*.";
const SCHEME_SEPARATOR: &str = "://";
/// The permission `scripting.registerContentScripts` takes.
const SCRIPTING_PERMISSION: &str = "scripting";

/// A host permission the build gained or lost. Chromium gives back only one it was loaded with,
/// which the applying checks.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostChange {
    /// The match pattern.
    pub pattern: String,
    /// Whether the build asks for it.
    pub is_granted: bool,
}

/// A content script entry the build added, in the shape `scripting.registerContentScripts` takes.
/// An entry with a key it has no word for fails to read.
#[derive(Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    deny_unknown_fields,
    rename_all(serialize = "camelCase", deserialize = "snake_case")
)]
pub struct Registration {
    matches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    exclude_matches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde(rename = "js")]
    scripts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    css: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_at: Option<String>,
    #[serde(default, rename(serialize = "allFrames", deserialize = "all_frames"))]
    is_all_frames: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    match_origin_as_fallback: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    world: Option<String>,
}

/// The patterns of the manifest's array under `key`.
fn patterns<'manifest>(manifest: &'manifest Value, key: &str) -> Vec<&'manifest str> {
    let listed = manifest.get(key).and_then(Value::as_array);
    listed
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn host_of(pattern: &str) -> &str {
    let is_every_url = pattern == EVERY_URL;
    if is_every_url {
        return EVERY_HOST;
    }
    let after_scheme = pattern
        .split_once(SCHEME_SEPARATOR)
        .map_or(pattern, |(_, rest)| rest);
    after_scheme.split('/').next().unwrap_or(after_scheme)
}

/// Whether some page may be matched by both patterns, judged by their hosts alone.
fn is_host_shared(one: &str, other: &str) -> bool {
    let (one, other) = (host_of(one), host_of(other));
    let covers = |wide: &str, host: &str| {
        let is_subdomain = wide
            .strip_prefix(SUBDOMAIN_PREFIX)
            .is_some_and(|domain| host == domain || host.ends_with(&format!(".{domain}")));
        wide == EVERY_HOST || wide == host || is_subdomain
    };
    covers(one, other) || covers(other, one)
}

/// The host permissions `built` gained or lost, or none where one it lost is a host its content
/// scripts still match: withholding it would stop those too, which a reload would not.
pub(super) fn hosts(loaded: &Value, built: &Value) -> Option<Vec<HostChange>> {
    const KEY: &str = "host_permissions";
    let (before, after) = (patterns(loaded, KEY), patterns(built, KEY));
    let scripts = built.get("content_scripts").and_then(Value::as_array);
    let matched: Vec<&str> = scripts
        .into_iter()
        .flatten()
        .flat_map(|script| patterns(script, "matches"))
        .collect();
    let lost = before.iter().filter(|pattern| !after.contains(pattern));
    let is_still_matched = lost
        .clone()
        .any(|pattern| matched.iter().any(|other| is_host_shared(pattern, other)));
    if is_still_matched {
        return None;
    }
    let change = |pattern: &&str, is_granted| HostChange {
        pattern: (*pattern).to_owned(),
        is_granted,
    };
    let gained = after.iter().filter(|pattern| !before.contains(pattern));
    Some(
        lost.map(|pattern| change(pattern, false))
            .chain(gained.map(|pattern| change(pattern, true)))
            .collect(),
    )
}

/// The entries `built` adds to the loaded ones, or none when one was changed or removed (the
/// browser keeps running what it was loaded with) or the extension can't register.
pub(super) fn added_scripts(loaded: &Value, built: &Value) -> Option<Vec<Registration>> {
    let entries = |manifest: &Value| {
        let listed = manifest.get("content_scripts").and_then(Value::as_array);
        listed.cloned().unwrap_or_default()
    };
    let (before, mut after) = (entries(loaded), entries(built));
    for entry in &before {
        let kept = after.iter().position(|each| each == entry)?;
        after.remove(kept);
    }
    let has_scripting = patterns(loaded, "permissions").contains(&SCRIPTING_PERMISSION);
    if !has_scripting {
        return None;
    }
    after
        .into_iter()
        .map(|entry| Registration::deserialize(entry).ok())
        .collect()
}
