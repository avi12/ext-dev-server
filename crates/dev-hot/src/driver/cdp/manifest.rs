//! A rebuilt manifest handed to the running extension: defaults through its own APIs, shortcuts
//! through the extensions page.

use serde_json::Value;
use tokio::sync::oneshot;

use crate::driver::cdp::{CdpClient, Command};
use crate::driver::BrowserDriver;
use crate::error::Result;
use crate::extension::manifest_change::chromium::{self, Plan};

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
        let Some(Plan { updates, shortcuts }) = chromium::plan(loaded, built) else {
            return Ok(false);
        };
        if !updates.is_empty() {
            let expression =
                UPDATE_EXPRESSION.replace("__UPDATES__", &serde_json::to_string(&updates)?);
            let Some(kept) = self.evaluate_in_background(&expression).await? else {
                return Ok(false);
            };
            report_kept(&kept);
        }
        if !shortcuts.is_empty() {
            let Some(id) = self.extension_id() else {
                return Ok(false);
            };
            let expression = SHORTCUT_EXPRESSION
                .replace("__ID__", &serde_json::to_string(id)?)
                .replace("__SHORTCUTS__", &serde_json::to_string(&shortcuts)?);
            let (reply, value) = oneshot::channel();
            self.tell(Command::OnExtensionsPage { expression, reply });
            let Ok(kept) = value.await else {
                return Ok(false);
            };
            report_kept(&kept?);
        }
        Ok(true)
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
