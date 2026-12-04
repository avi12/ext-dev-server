//! The manifest handed to every process. A policy holds the web accessible resources, CSP and
//! background an add-on was started with and can't be changed, so for those a new one takes its
//! place; content scripts are swapped in whichever policy stands.

/// Follows [`super::reading`].
pub(super) const SCRIPT: &str = r#"
  extension.initSharedData();
  Services.ppmm.sharedData.flush();
  // Runs here for the parent's policy, and in each content process. Content scripts only new files
  // declare also run in the open documents
  const apply = (data, isContentProcess) => {
    if (isContentProcess !== (Services.appinfo.processType === Services.appinfo.PROCESS_TYPE_CONTENT)) return;
    let policy = WebExtensionPolicy.getByID(data.id);
    if (!policy) return;
    const { ExtensionProcessScript } = ChromeUtils.importESModule("resource://gre/modules/ExtensionProcessScript.sys.mjs");
    const { extensions } = ExtensionProcessScript;
    const child = isContentProcess && extensions.has(policy) ? extensions.get(policy) : null;
    if (data.isRemade) {
      const source = isContentProcess ? Services.cpmm.sharedData.get(`extension/${data.id}/`) : policy.extension;
      policy.active = false;
      policy = ExtensionProcessScript.initExtension(source);
      if (!isContentProcess) {
        policy.extension = source;
        source.policy = policy;
      }
    }
    policy.optionalPermissions = data.optional;
    // Open documents keep their side of the add-on, which reads the new policy and manifest.
    // `runtime.getManifest` and `i18n` answer from what it cached as it was first asked
    if (child) {
      if (data.isRemade) {
        extensions.set(policy, child);
        policy.weakExtension = Cu.getWeakReference(child);
        child.policy = policy;
      }
      child._manifest = null;
      child._localeData = null;
    }
    if (!data.next) return;
    const signature = script => JSON.stringify([
      script.jsPaths ?? [], script.cssPaths ?? [],
      [...(script.matches?.patterns?.map(each => each.pattern) ?? script.matches)].sort(),
      script.runAt || "document_idle", !!script.allFrames, script.world || "ISOLATED"
    ]);
    const files = script => [...(script.jsPaths ?? []), ...(script.cssPaths ?? [])];
    // A policy made anew already lists the new ones; the scripts registered at runtime stay
    const listed = (data.isRemade ? data.next : data.loaded).map(signature);
    const others = [];
    for (const script of [...policy.contentScripts]) {
      const at = listed.indexOf(signature(script));
      if (at >= 0) listed.splice(at, 1);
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
    isRemade: plan.isPolicyRemade,
    optional: extension.optionalPermissions,
    loaded: loadedScripts,
    next: changed.has("content_scripts") ? extension.contentScripts.map(resolved) : null
  };
  apply(data, false);
  Services.ppmm.loadProcessScript("data:," + encodeURIComponent(`(${apply})(${JSON.stringify(data)}, true)`), false);
"#;
