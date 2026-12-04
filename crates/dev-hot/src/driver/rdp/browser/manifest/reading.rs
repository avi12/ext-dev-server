//! The manifest read again by the running add-on, and what has to let go of the old one first.

/// Leaves `loadedScripts`, `resolved`, `remade`, `rulesets` and the helpers for rulesets.
pub(super) const SCRIPT: &str = r#"
  const { ExtensionData } = load("Extension");
  const { ExtensionPermissions } = load("ExtensionPermissions");
  const { ExtensionParent } = load("ExtensionParent");
  // Read apart first, so a manifest Firefox refuses leaves the running add-on as it is
  const fresh = new ExtensionData(extension.rootURI, extension.isPrivileged);
  if (!changed.has("manifest_version")) fresh.manifestVersion = extension.manifestVersion;
  await fresh.loadManifest();
  if (fresh.errors.length) throw new Error(fresh.errors.join("; "));
  const loaded = extension.manifest;
  const resolved = script => ({
    ...script,
    jsPaths: (script.jsPaths ?? []).map(url),
    cssPaths: (script.cssPaths ?? []).map(url)
  });
  const loadedScripts = extension.contentScripts.map(resolved);

  // Permissions are persisted first: the manifest is read again with them
  const requested = data => ({
    permissions: new Set(data.getRequiredPermissions().permissions),
    origins: new Set(data.getManifestOrigins())
  });
  const minus = (from, other) => [...from].filter(each => !other.has(each));
  const before = requested(extension);
  const after = requested(fresh);
  let isApiChanged = false;
  const deltas = [["remove", before, after], ["add", after, before]].map(([change, from, to]) => {
    const delta = { permissions: minus(from.permissions, to.permissions), origins: minus(from.origins, to.origins) };
    isApiChanged ||= delta.permissions.length > 0;
    return [change, delta];
  });

  // Static rulesets are switched off while the loaded manifest still names them
  const isRulesetChange = changed.has("declarative_net_request") || isApiChanged;
  const hasRulesets = () => ["declarativeNetRequest", "declarativeNetRequestWithHostAccess"]
    .some(name => extension.hasPermission(name));
  const resources = () => extension.manifest.declarative_net_request?.rule_resources ?? [];
  let rulesets = null;
  if (isRulesetChange && hasRulesets()) {
    const { ExtensionDNR } = load("ExtensionDNR");
    const { ExtensionDNRStore } = load("ExtensionDNRStore");
    await ExtensionDNR.ensureInitialized(extension);
    const enabled = [...ExtensionDNR.getRuleManager(extension).enabledStaticRulesetIds];
    rulesets = { enabled, declared: new Map(resources().map(each => [each.id, each.enabled])) };
    if (enabled.length) await ExtensionDNRStore.updateEnabledStaticRulesets(extension, { disableRulesetIds: enabled });
  }

  // The parts of Firefox made anew, or going, let go of the loaded manifest. A button redefaulted
  // stays, as does a background that only starts again
  const { apiManager } = extension;
  const isKept = key => {
    const isInBoth = isPresent(loaded, key) && isPresent(fresh.manifest, key);
    const isStaying = redefaulted.has(key) || key === "background";
    return key === "declarative_net_request" || (isInBoth && isStaying);
  };
  const remade = [...changed].filter(key => apiManager.manifestKeys.has(key) && !isKept(key));
  const instances = apiManager.apis.get(extension);
  const modules = [];
  for (const key of remade) {
    const name = apiManager.manifestKeys.get(key);
    const instance = instances.get(name);
    if (!instance) continue;
    modules.push(instance.constructor);
    instance.onShutdown?.(false);
    // It stays listed for the add-on's shutdown, which must not run this again
    instance.onShutdown = () => {};
    instances.delete(name);
  }

  const changes = deltas.filter(([, delta]) => delta.permissions.length + delta.origins.length > 0);
  for (const [change, delta] of changes) {
    await ExtensionPermissions[change](extension.id, delta);
  }
  await ExtensionParent.StartupCache.clearAddonData(extension.id);
  extension.localeData = null;
  extension.rawManifest = await extension.readJSON("manifest.json");
  await extension.loadManifest();
  await extension.initLocale();
  extension._setupStartupPermissions();
  extension.updatePermissions("ADDON_UPGRADE");
  // The content processes, which build the APIs, are told apart from persisting: Firefox hands
  // them the manifest it holds as it tells them
  for (const [change, delta] of changes) extension.emit(`${change}-permissions`, { ...delta, data_collection: [] });
  // What an update does, which drops the settings a gone key made: the new tab page, the home page
  for (const module of modules) await module.onUpdate?.(extension.id, extension.manifest);
"#;
