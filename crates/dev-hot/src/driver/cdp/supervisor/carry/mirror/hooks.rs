//! The JavaScript that has the background and the extension's pages report their state as it
//! changes.

use crate::continuity::state::SAVE_EXPRESSION;

/// Reports `storage.session` as it changes, and the state `__SAVE__` lists after each call of the
/// extension's that changes it. A tab moved or pinned makes no target event, so it is told too.
const HOOKS: &str = r#"(() => {
  const report = globalThis.__devState;
  if (!report || globalThis.__devMirrored) return;
  globalThis.__devMirrored = true;
  const api = globalThis.chrome;
  const send = message => report(JSON.stringify(message));
  const own = listener => {
    listener.isDevServerOwn = true;
    return listener;
  };
  let isReading = false;
  let isOutdated = false;
  const refresh = async () => {
    isOutdated = true;
    if (isReading) return;
    isReading = true;
    while (isOutdated) {
      isOutdated = false;
      send({ kind: "runtime", state: await __SAVE__ });
    }
    isReading = false;
  };
  const changers = [
    [api?.alarms, ["create", "clear", "clearAll"]],
    [api?.scripting, ["registerContentScripts", "updateContentScripts", "unregisterContentScripts"]],
    [api?.userScripts, ["register", "update", "unregister", "configureWorld", "resetWorldConfiguration"]],
    [api?.declarativeNetRequest, ["updateSessionRules", "updateEnabledRulesets"]]
  ];
  for (const [owner, names] of changers) {
    for (const name of names) {
      const original = owner?.[name];
      if (typeof original !== "function") continue;
      owner[name] = function (...args) {
        const outcome = original.apply(this, args);
        // A call with a callback is read back after it, in the order the browser takes them
        if (outcome?.then) outcome.then(refresh, () => {});
        else setTimeout(refresh);
        return outcome;
      };
    }
  }
  // The files an insertion names and the documents it reached, so a rebuilt file can be inserted
  // there again
  const scripting = api?.scripting;
  for (const [name, kind] of [["insertCSS", "inserted"], ["removeCSS", "removed"]]) {
    const original = scripting?.[name];
    if (typeof original !== "function") continue;
    scripting[name] = function (injection, ...rest) {
      const outcome = original.call(this, injection, ...rest);
      if (!injection?.files) return outcome;
      const { target, files, origin } = injection;
      const tell = async () => {
        const reached = kind === "inserted" ? await scripting.executeScript({ target, func: () => 0 }) : [];
        send({ kind, insertion: { tabId: target.tabId, documentIds: reached.map(({ documentId }) => documentId), files, origin } });
      };
      if (outcome?.then) outcome.then(tell, () => {}).catch(() => {});
      else setTimeout(() => tell().catch(() => {}));
      return outcome;
    };
  }
  api?.alarms?.onAlarm.addListener(own(() => refresh()));
  const session = api?.storage?.session;
  session?.onChanged.addListener(own(changes => {
    const entries = Object.entries(changes);
    send({
      kind: "session",
      set: Object.fromEntries(entries.filter(([, change]) => "newValue" in change)
        .map(([key, change]) => [key, change.newValue])),
      removed: entries.filter(([, change]) => !("newValue" in change)).map(([key]) => key)
    });
  }));
  session?.get(null).then(items => send({ kind: "session", set: items, removed: [] }));
  const moved = own(() => send({ kind: "tabs" }));
  api?.tabs?.onMoved.addListener(moved);
  api?.tabs?.onUpdated.addListener(own((_, change) => "pinned" in change && moved()));
  refresh();
})();"#;

/// The statements that start the reports of the context they run in, once.
pub(in crate::driver::cdp::supervisor) fn report_changes() -> String {
    HOOKS.replace("__SAVE__", SAVE_EXPRESSION)
}
