//! A rebuilt manifest handed to the running extension: defaults and added content scripts through
//! its own APIs, shortcuts and host permissions through the extensions page.

use serde_json::Value;
use tokio::sync::oneshot;

use crate::driver::cdp::{CdpClient, Command};
use crate::driver::BrowserDriver;
use crate::error::Result;
use crate::extension::manifest_change::chromium::{
    self, HostChange, Registration, Shortcut, Update,
};
use crate::extension::manifest_change::own_registration_prefix;

/// Sets each default of `__UPDATES__` that still is the loaded manifest's, one the extension set
/// itself being its state. Answers the kinds kept.
const UPDATE_EXPRESSION: &str = r#"(async updates => {
  const text = value => {
    const key = /^__MSG_(\w+)__$/.exec(value ?? "")?.[1];
    return key ? chrome.i18n.getMessage(key) : value;
  };
  const url = path => (path ? chrome.runtime.getURL(path) : "");
  const rooted = path => "/" + path.replace(/^\//, "");
  const action = chrome.action ?? chrome.browserAction;
  const name = chrome.runtime.getManifest().name;
  const sidebar = () => globalThis.opr.sidebarAction;
  const read = (api, method) => new Promise(resolve => api[method]({}, resolve));
  const kept = [];
  for (const { kind, from, to } of updates) {
    if (kind === "title") {
      const shown = await action.getTitle({});
      const isDefault = shown === text(from) || (!from && (shown === "" || shown === name));
      if (isDefault) await action.setTitle({ title: text(to) ?? name });
      else kept.push(kind);
    } else if (kind === "popup") {
      if (await action.getPopup({}) === url(from)) await action.setPopup({ popup: url(to) });
      else kept.push(kind);
    } else if (kind === "icon") {
      const path = typeof to === "string"
        ? rooted(to)
        : Object.fromEntries(Object.entries(to).map(([size, file]) => [size, rooted(file)]));
      globalThis.__devBuiltIcon = path;
      if (globalThis.__devIcon) kept.push(kind);
      else await (action.setIcon.ofBrowser ?? action.setIcon).call(action, { path });
    } else if (kind === "panelPath") {
      const { path } = await chrome.sidePanel.getOptions({});
      if (rooted(path ?? "") === rooted(from)) await chrome.sidePanel.setOptions({ path: to });
      else kept.push(kind);
    } else if (kind === "panelOpen") {
      await chrome.sidePanel.setOptions({ path: to, enabled: true });
    } else if (kind === "panelClose") {
      await chrome.sidePanel.setOptions({ enabled: false });
    } else if (kind === "sidebarTitle") {
      if (await read(sidebar(), "getTitle") === (text(from) ?? name)) sidebar().setTitle({ title: text(to) ?? name });
      else kept.push(kind);
    } else {
      if (await read(sidebar(), "getPanel") === url(from)) sidebar().setPanel({ panel: url(to) });
      else kept.push(kind);
    }
  }
  return kept;
})(__UPDATES__)"#;

/// On the extensions page: withholds or gives back each host permission of `__HOSTS__`. A call
/// for a host the extension wasn't loaded with does nothing, which [`HOSTS_TAKEN_EXPRESSION`]
/// finds.
const HOSTS_EXPRESSION: &str = r"(async (id, hosts) => {
  for (const { pattern, isGranted } of hosts) {
    const call = isGranted ? 'addHostPermission' : 'removeHostPermission';
    await chrome.developerPrivate[call](id, pattern).catch(() => {});
  }
  return true;
})(__ID__, __HOSTS__)";

/// In the background: whether it now reaches each host of `__HOSTS__` as the build says.
const HOSTS_TAKEN_EXPRESSION: &str = r"(async hosts => {
  const taken = await Promise.all(hosts.map(async ({ pattern, isGranted }) =>
    await chrome.permissions.contains({ origins: [pattern] }) === isGranted));
  return taken.every(Boolean);
})(__HOSTS__)";

/// Registers the added entries of `__SCRIPTS__`, which the swap that follows starts in the open
/// tabs. `false` where the extension doesn't reach every match.
const REGISTER_EXPRESSION: &str = concat!(
    r"(async (prefix, scripts) => {
  const origins = [...new Set(scripts.flatMap(script => script.matches))];
  if (!await chrome.permissions.contains({ origins })) return false;
  const stamp = Date.now();
  await chrome.scripting.registerContentScripts(scripts.map((script, at) =>
    ({ ...script, id: prefix + stamp + ':' + at, persistAcrossSessions: false })));
  return true;
})('",
    own_registration_prefix!(),
    r"', __SCRIPTS__)"
);

/// On the extensions page: rebinds each command still bound as the loaded manifest suggested.
/// Answers the commands left as they were.
const SHORTCUT_EXPRESSION: &str = r"(async (id, shortcuts) => {
  const bound = async command =>
    (await chrome.developerPrivate.getExtensionInfo(id)).commands.find(each => each.name === command)?.keybinding;
  const kept = [];
  for (const { command, from, to } of shortcuts) {
    if (await bound(command) !== from) {
      kept.push(command);
      continue;
    }
    await chrome.developerPrivate.updateExtensionCommand({ extensionId: id, commandName: command, keybinding: to });
    if (await bound(command) !== to) kept.push(command);
  }
  return kept;
})(__ID__, __SHORTCUTS__)";

impl CdpClient {
    /// Applies what `built` changed of `loaded` to the running extension; false when part of it
    /// takes a reload, or the extension is out of reach.
    pub(super) async fn apply_manifest_change(
        &self,
        loaded: &Value,
        built: &Value,
    ) -> Result<bool> {
        let Some(plan) = chromium::plan(loaded, built) else {
            return Ok(false);
        };
        // The hosts first: an added script runs on those it is given back
        let is_taken = self.change_hosts(&plan.hosts).await?
            && self.update_defaults(&plan.updates).await?
            && self.rebind(&plan.shortcuts).await?
            && self.register(&plan.registrations).await?;
        Ok(is_taken)
    }

    async fn update_defaults(&self, updates: &[Update]) -> Result<bool> {
        if updates.is_empty() {
            return Ok(true);
        }
        let expression = UPDATE_EXPRESSION.replace("__UPDATES__", &serde_json::to_string(updates)?);
        let Some(kept) = self.evaluate_in_background(&expression).await? else {
            return Ok(false);
        };
        report_kept(&kept);
        Ok(true)
    }

    async fn rebind(&self, shortcuts: &[Shortcut]) -> Result<bool> {
        if shortcuts.is_empty() {
            return Ok(true);
        }
        let expression =
            SHORTCUT_EXPRESSION.replace("__SHORTCUTS__", &serde_json::to_string(shortcuts)?);
        let Some(kept) = self.on_extensions_page(&expression).await? else {
            return Ok(false);
        };
        report_kept(&kept);
        Ok(true)
    }

    async fn change_hosts(&self, hosts: &[HostChange]) -> Result<bool> {
        if hosts.is_empty() {
            return Ok(true);
        }
        let hosts = serde_json::to_string(hosts)?;
        let change = HOSTS_EXPRESSION.replace("__HOSTS__", &hosts);
        if self.on_extensions_page(&change).await?.is_none() {
            return Ok(false);
        }
        let check = HOSTS_TAKEN_EXPRESSION.replace("__HOSTS__", &hosts);
        let taken = self.evaluate_in_background(&check).await?;
        Ok(taken == Some(Value::Bool(true)))
    }

    async fn register(&self, registrations: &[Registration]) -> Result<bool> {
        if registrations.is_empty() {
            return Ok(true);
        }
        let scripts = serde_json::to_string(registrations)?;
        let expression = REGISTER_EXPRESSION.replace("__SCRIPTS__", &scripts);
        let registered = self.evaluate_in_background(&expression).await?;
        Ok(registered == Some(Value::Bool(true)))
    }

    /// What `expression`, its `__ID__` the extension's, resolves to on the extensions page; none
    /// when that is out of reach.
    async fn on_extensions_page(&self, expression: &str) -> Result<Option<Value>> {
        let Some(id) = self.extension_id() else {
            return Ok(None);
        };
        let expression = expression.replace("__ID__", &serde_json::to_string(id)?);
        let (reply, value) = oneshot::channel();
        self.tell(Command::OnExtensionsPage { expression, reply });
        let Ok(value) = value.await else {
            return Ok(None);
        };
        value.map(Some)
    }

    fn extension_id(&self) -> Option<&str> {
        let origin = self.origin.as_deref()?;
        let address = origin.strip_prefix("chrome-extension://")?;
        Some(address.trim_end_matches('/'))
    }
}

/// Says which values were left as the extension or the user set them.
fn report_kept(kept: &Value) {
    let names: Vec<&str> = kept
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !names.is_empty() {
        tracing::info!("Kept as set at runtime: {}", names.join(", "));
    }
}
