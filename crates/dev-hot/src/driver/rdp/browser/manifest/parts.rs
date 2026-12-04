//! Each changed key's part of Firefox handed the new value: its API made anew or its defaults set,
//! the static rulesets switched, and the add-ons page's record.

/// Follows [`super::policy`].
pub(super) const SCRIPT: &str = r#"
  const { manifest } = extension;
  for (const key of remade) {
    if (isPresent(manifest, key)) await apiManager.asyncEmitManifestEntry(extension, key);
  }

  // The defaults alone: what the extension set at runtime stays over them. A button also shows the
  // name and, without an icon of its own, the add-on's
  const isRedrawn = ["icons", "name", "default_locale"].some(key => changed.has(key));
  const defaultsOf = (key, name, icons) => ({
    title: key.default_title || extension.name,
    [name]: url(key.default_popup ?? key.default_panel),
    ...((key.default_icon ?? icons) && {
      icon: ExtensionParent.IconDetails.normalize({ path: key.default_icon ?? icons, themeIcons: key.theme_icons }, extension)
    })
  });
  for (const [key, apiName, field, popup, icons] of [
    ["action", "browserAction", "action", "popup", manifest.icons],
    ["browser_action", "browserAction", "action", "popup", manifest.icons],
    ["page_action", "pageAction", "action", "popup"],
    ["sidebar_action", "sidebarAction", null, "panel"]
  ]) {
    const isDue = (changed.has(key) || isRedrawn) && isPresent(manifest, key) && !remade.includes(key);
    if (!isDue) continue;
    const instance = await apiManager.asyncGetAPI(apiName, extension);
    const holder = field ? instance?.[field] : instance;
    if (!holder) throw new Error(apiName + " is not part of this Firefox");
    Object.assign(holder.defaults, defaultsOf(manifest[key], popup, icons));
    holder.updateOnChange();
  }

  if (isRulesetChange && hasRulesets()) {
    const { ExtensionDNR } = load("ExtensionDNR");
    const { ExtensionDNRStore } = load("ExtensionDNRStore");
    if (!rulesets) {
      delete extension._dnrReady;
      await ExtensionDNR.ensureInitialized(extension);
    } else {
      // A ruleset keeps what the extension switched, unless the manifest now says otherwise
      const wanted = resources().filter(({ id, enabled }) => {
        const isSameDeclaration = rulesets.declared.get(id) === enabled;
        return isSameDeclaration ? rulesets.enabled.includes(id) : enabled;
      }).map(each => each.id);
      if (wanted.length) await ExtensionDNRStore.updateEnabledStaticRulesets(extension, { enableRulesetIds: wanted });
    }
  } else if (rulesets) {
    load("ExtensionDNR").ExtensionDNR.clearRuleManager(extension);
    delete extension._dnrReady;
  }

  const { AddonManager, AddonManagerPrivate } = ChromeUtils.importESModule("resource://gre/modules/AddonManager.sys.mjs");
  const addon = await AddonManager.getAddonByID(extension.id);
  const record = addon?.__AddonInternal__;
  if (record) {
    const options = extension.optionsPageProperties;
    record.selectedLocale.name = record.defaultLocale.name = manifest.name;
    record.icons = manifest.icons ?? {};
    record.optionsURL = options?.page ?? null;
    const shownIn = options?.open_in_tab ? AddonManager.OPTIONS_TYPE_TAB : AddonManager.OPTIONS_TYPE_INLINE_BROWSER;
    record.optionsType = options ? shownIn : null;
    AddonManagerPrivate.callAddonListeners("onPropertyChanged", addon, ["name", "icons"]);
  }
"#;
