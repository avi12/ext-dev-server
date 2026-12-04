//! A rebuilt manifest taken by the loaded add-on without a reinstall, from the parent process:
//! the manifest is read again and each changed key's part of Firefox is handed the new value.

use std::collections::BTreeSet;

use serde::Deserialize;

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;
use crate::extension::manifest_change::ManifestKey;

/// Applies the keys of `__KEYS__`. Permissions go through `ExtensionPermissions`; content
/// scripts are swapped in each process's policy, an entry whose files no loaded entry had also
/// running in the open tabs it matches.
const APPLY_EXPRESSION: &str = r#"(async keys => {
  const changed = new Set(keys);
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension) throw new Error("the add-on is not running");
  const { ExtensionData } = ChromeUtils.importESModule("resource://gre/modules/Extension.sys.mjs");
  const { ExtensionPermissions } = ChromeUtils.importESModule("resource://gre/modules/ExtensionPermissions.sys.mjs");
  const fresh = new ExtensionData(extension.rootURI, extension.isPrivileged);
  fresh.manifestVersion = extension.manifestVersion;
  await fresh.loadManifest();
  if (fresh.errors.length) throw new Error(fresh.errors.join("; "));
  const requested = () => ({
    permissions: new Set(extension.getRequiredPermissions().permissions),
    origins: new Set(extension.getManifestOrigins())
  });
  const before = requested();
  const url = path => (path ? new URL(path, extension.baseURL).href : "");
  const resolved = script => ({
    ...script,
    jsPaths: (script.jsPaths ?? []).map(url),
    cssPaths: (script.cssPaths ?? []).map(url)
  });
  const loadedScripts = extension.contentScripts.map(resolved);
  // The changed keys alone: the loaded ones hold URLs already resolved
  for (const key of changed) {
    extension.manifest[key] = fresh.manifest[key];
    extension.rawManifest[key] = fresh.rawManifest[key];
  }
  if (changed.has("devtools_page")) extension.manifest.devtools_page = url(extension.manifest.devtools_page);
  const after = requested();
  const minus = (from, other) => [...from].filter(each => !other.has(each));
  let isApiChanged = false;
  for (const [change, from, to] of [["remove", before, after], ["add", after, before]]) {
    const delta = {
      permissions: minus(from.permissions, to.permissions),
      origins: minus(from.origins, to.origins)
    };
    isApiChanged ||= delta.permissions.length > 0;
    const isAny = delta.permissions.length + delta.origins.length > 0;
    if (isAny) await ExtensionPermissions[change](extension.id, delta, extension);
  }
  const api = async name => {
    const instance = await extension.apiManager.asyncGetAPI(name, extension);
    if (!instance) throw new Error(name + " is not part of this Firefox");
    return instance;
  };
  const { manifest } = extension;
  const button = manifest.action ?? manifest.browser_action;
  const { ExtensionParent } = ChromeUtils.importESModule("resource://gre/modules/ExtensionParent.sys.mjs");
  // The defaults alone: what the extension set at runtime stays over them
  const defaultsOf = (key, name) => ({
    title: key.default_title || extension.name,
    [name]: url(key.default_popup ?? key.default_panel),
    ...(key.default_icon && {
      icon: ExtensionParent.IconDetails.normalize({ path: key.default_icon, themeIcons: key.theme_icons }, extension)
    })
  });
  if (changed.has("action") || changed.has("browser_action")) {
    const { action } = await api("browserAction");
    Object.assign(action.defaults, defaultsOf(button, "popup"));
    action.updateOnChange();
  }
  if (changed.has("page_action")) {
    const { action } = await api("pageAction");
    Object.assign(action.defaults, defaultsOf(manifest.page_action, "popup"));
    action.updateOnChange();
  }
  if (changed.has("sidebar_action")) {
    const sidebar = await api("sidebarAction");
    Object.assign(sidebar.defaults, defaultsOf(manifest.sidebar_action, "panel"));
    sidebar.updateOnChange();
  }
  for (const [key, name] of [["commands", "commands"], ["omnibox", "omnibox"], ["devtools_page", "devtools"], ["chrome_url_overrides", "urlOverrides"]]) {
    if (!changed.has(key)) continue;
    const instance = await api(name);
    instance.onShutdown?.();
    await instance.onManifestEntry(key);
  }
  if (changed.has("content_scripts")) extension.contentScripts = fresh.contentScripts.map(resolved);
  // Runs here for the parent's policy, and in each content process
  const apply = (data, isContentProcess) => {
    if (isContentProcess !== (Services.appinfo.processType === Services.appinfo.PROCESS_TYPE_CONTENT)) return;
    const policy = WebExtensionPolicy.getByID(data.id);
    if (!policy) return;
    policy.optionalPermissions = data.optional;
    if (isContentProcess) {
      // What `runtime.getManifest` answers from, cached since the process first asked
      const { ExtensionProcessScript } = ChromeUtils.importESModule("resource://gre/modules/ExtensionProcessScript.sys.mjs");
      const child = ExtensionProcessScript.getExtensionChild(data.id);
      if (child) child._manifest = data.manifest;
    }
    if (!data.next) return;
    const signature = script => JSON.stringify([
      script.jsPaths ?? [], script.cssPaths ?? [],
      [...(script.matches?.patterns?.map(each => each.pattern) ?? script.matches)].sort(),
      script.runAt || "document_idle", !!script.allFrames, script.world || "ISOLATED"
    ]);
    const files = script => [...(script.jsPaths ?? []), ...(script.cssPaths ?? [])];
    const loaded = data.loaded.map(signature);
    const others = [];
    for (const script of [...policy.contentScripts]) {
      const at = loaded.indexOf(signature(script));
      if (at >= 0) loaded.splice(at, 1);
      else others.push(script);
      policy.unregisterContentScript(script);
    }
    const known = new Set(data.loaded.flatMap(files));
    const isNew = script => files(script).every(file => !known.has(file));
    const register = script => policy.registerContentScript(script);
    const declared = options => new WebExtensionContentScript(policy, options);
    const added = data.next.filter(isNew);
    added.map(declared).forEach(register);
    if (added.length && isContentProcess) policy.injectContentScripts();
    data.next.filter(script => !isNew(script)).map(declared).forEach(register);
    others.forEach(register);
  };
  const data = {
    id: extension.id,
    manifest: extension.manifest,
    optional: extension.optionalPermissions,
    loaded: loadedScripts,
    next: changed.has("content_scripts") ? extension.contentScripts : null
  };
  extension.setSharedData("", extension.serialize());
  extension.setSharedData("manifest", extension.manifest);
  Services.ppmm.sharedData.flush();
  apply(data, false);
  Services.ppmm.loadProcessScript("data:," + encodeURIComponent(`(${apply})(${JSON.stringify(data)}, true)`), false);
  return { isApiChanged };
})(__KEYS__)"#;

/// What applying took.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::rdp) struct Applied {
    /// Whether API permissions changed, which a document sees once it starts again.
    pub(in crate::driver::rdp) is_api_changed: bool,
}

/// Has the add-on take the changed `keys` from its manifest on disk.
pub(in crate::driver::rdp) async fn apply(
    connection: &Connection,
    keys: &BTreeSet<ManifestKey>,
) -> Result<Applied> {
    let expression = APPLY_EXPRESSION.replace("__KEYS__", &serde_json::to_string(keys)?);
    let applied = value_in_parent(connection, &expression).await?;
    Ok(serde_json::from_value(applied)?)
}
