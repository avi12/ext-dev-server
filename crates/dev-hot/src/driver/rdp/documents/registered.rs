//! The content scripts the add-on registered at runtime, as the parent process holds them: those of
//! `scripting.registerContentScripts` and of Manifest V2's `contentScripts.register`, which no
//! extension API lists. Asking wakes no sleeping background.

use serde_json::Value;

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;
use crate::extension::content_scripts::ContentScriptEntry;

/// Each registration in the shape `scripting.getRegisteredContentScripts` answers, its files by
/// their path in the build. User scripts run in worlds of their own and are left out.
const LIST_EXPRESSION: &str = r#"(() => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension) return [];
  const root = extension.baseURI.spec;
  const files = urls => (urls ?? []).filter(url => url.startsWith(root)).map(url => url.slice(root.length).split("?")[0]);
  const patterns = value => Array.from(value?.patterns ?? value ?? [], entry => String(entry.pattern ?? entry));
  return [...extension.registeredContentScripts.values()]
    .filter(options => !options.userScriptOptions && !options.isUserScript)
    .map(options => ({
      matches: patterns(options.matches),
      excludeMatches: patterns(options.excludeMatches),
      include_globs: patterns(options.includeGlobs),
      exclude_globs: patterns(options.excludeGlobs),
      allFrames: Boolean(options.allFrames),
      matchOriginAsFallback: Boolean(options.matchOriginAsFallback ?? options.matchAboutBlank),
      world: options.world,
      js: files(options.jsPaths),
      css: files(options.cssPaths),
    }))
    .filter(entry => entry.js.length || entry.css.length);
})()"#;

/// The add-on's registrations.
pub(in crate::driver::rdp) async fn list(
    connection: &Connection,
) -> Result<Vec<ContentScriptEntry>> {
    let listed: Value = value_in_parent(connection, LIST_EXPRESSION).await?;
    Ok(serde_json::from_value(listed)?)
}
