//! The extension's `_locales`, as `chrome.i18n` reads them: a stand-in for `getMessage` in a world
//! that can't reach the extension, and the check that the running extension has the build's
//! messages.

use crate::extension::refresh::manifest::ManifestView;
use serde::Deserialize;
use std::path::Path;
use std::sync::LazyLock;

use serde_json::{Map, Value};

use crate::error::Result;
use crate::extension::refresh::PageRefresh;

/// Where a build keeps its messages, one folder per locale.
const LOCALES_DIRECTORY: &str = "_locales";
const MESSAGES_FILE: &str = "messages.json";

/// Makes `chrome.i18n` from the build's messages: called with every locale's messages, the
/// manifest's `default_locale`, the locale the browser chose (`current_locale`) and the extension's
/// id. Messages are looked up the browser's way: the chosen locale, then its language alone, then
/// the default; placeholders, then `$1`-`$9` and `$$`; the `@@` messages are predefined.
pub const I18N_FACTORY: &str = r#"((locales, defaultLocale, current, extensionId) => {
  const chosen = current ?? defaultLocale ?? "en";
  const chain = [chosen, chosen.split("_")[0], defaultLocale].filter(Boolean);
  const messages = {};
  for (const locale of [...chain].reverse()) {
    for (const [key, entry] of Object.entries(locales?.[locale] ?? {})) {
      messages[key.toLowerCase()] = entry;
    }
  }
  const language = chosen.split("_")[0];
  const isRightToLeft = ["ar", "dv", "fa", "he", "iw", "ku", "ps", "sd", "ug", "ur", "yi"].includes(language);
  const predefined = {
    extension_id: extensionId,
    ui_locale: chosen,
    bidi_dir: isRightToLeft ? "rtl" : "ltr",
    bidi_reversed_dir: isRightToLeft ? "ltr" : "rtl",
    bidi_start_edge: isRightToLeft ? "right" : "left",
    bidi_end_edge: isRightToLeft ? "left" : "right"
  };
  const getMessage = (name, substitutions) => {
    const key = String(name).toLowerCase();
    if (key.startsWith("@@")) return predefined[key.slice(2)] ?? "";
    const entry = messages[key];
    if (!entry) return "";
    const values = substitutions === undefined ? [] : [].concat(substitutions).map(String);
    if (values.length > 9) return undefined;
    const placeholders = {};
    for (const [placeholder, details] of Object.entries(entry.placeholders ?? {})) {
      placeholders[placeholder.toLowerCase()] = details?.content ?? "";
    }
    return String(entry.message ?? "")
      .replace(/\$([a-z0-9_@]+)\$/gi, (whole, placeholder) => placeholders[placeholder.toLowerCase()] ?? whole)
      .replace(/\$(\$|[1-9])/g, (_, digit) => (digit === "$" ? "$" : values[digit - 1] ?? ""));
  };
  return { getMessage, uiLanguage: chosen.replace("_", "-"), keys: Object.keys(messages) };
})"#;

/// Whether the output `file` is one of the build's messages.
pub(super) fn is_locale_file(file: &str) -> bool {
    file.strip_prefix(LOCALES_DIRECTORY)
        .is_some_and(|below| below.starts_with('/'))
}

/// What a refresh not read from a build has for messages.
static NO_LOCALES: LazyLock<Value> = LazyLock::new(|| Value::Object(Map::new()));

/// Every locale's messages in the build at `output_directory`, by locale; empty without
/// `_locales`. A file that can't be read or parsed is left out, as the browser would refuse the
/// extension anyway.
pub(super) fn read_locales(output_directory: &Path) -> Value {
    let directory = output_directory.join(LOCALES_DIRECTORY);
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Value::Object(Map::new());
    };
    let locales = entries.filter_map(|entry| {
        let entry = entry.ok()?;
        let locale = entry.file_name().to_str()?.to_owned();
        let text = std::fs::read_to_string(entry.path().join(MESSAGES_FILE)).ok()?;
        Some((locale, serde_json::from_str::<Value>(&text).ok()?))
    });
    Value::Object(locales.collect())
}

impl PageRefresh {
    /// Every locale's messages in the build, by locale, as read with it.
    pub fn locales(&self) -> &Value {
        if self.messages.is_null() {
            return &NO_LOCALES;
        }
        &self.messages
    }

    /// Statements on one line that have `chrome.i18n.getMessage` of the extension context they run
    /// in answer from this build's messages, which the browser read only as it loaded the
    /// extension; as an expression they answer `"ok"`.
    pub fn message_override_expression(&self, previous: &Value) -> Result<String> {
        let previous = serde_json::to_string(previous)?;
        let locales = serde_json::to_string(self.locales())?;
        let default_locale = serde_json::to_string(&self.default_locale())?;
        let factory = I18N_FACTORY.replace('\n', " ");
        let previous = format!("{factory}({previous}, {default_locale}, chosen, api.runtime.id)");
        let localized = self.localized_statements(&previous)?;
        Ok(format!(
            r#"(() => {{ const api = globalThis.chrome; if (!api?.runtime?.id || !api.i18n) return "ok"; const current = api.i18n.getMessage("@@ui_locale") || api.runtime.getManifest().current_locale; const chosen = current?.replace("-", "_"); const built = {factory}({locales}, {default_locale}, chosen, api.runtime.id); for (const i18n of [api.i18n, globalThis.browser?.i18n]) {{ if (i18n) i18n.getMessage = built.getMessage; }} {localized} return "ok"; }})()"#
        ))
    }

    /// The manifest's `default_locale`.
    pub fn default_locale(&self) -> Option<&str> {
        ManifestView::deserialize(&self.manifest)
            .ok()?
            .default_locale
    }

    /// Evaluates, in a world that reaches the extension, to `null` without one, else to the
    /// manifest it was loaded with (`manifest`) and the keys of the build's messages that the
    /// running extension answers otherwise (`staleMessages`).
    pub fn loaded_state_expression(&self) -> Result<String> {
        let locales = serde_json::to_string(self.locales())?;
        let default_locale = serde_json::to_string(&self.default_locale())?;
        Ok(format!(
            r"globalThis.chrome?.runtime?.id ? (() => {{
  const manifest = chrome.runtime.getManifest();
  const built = {I18N_FACTORY}({locales}, {default_locale}, manifest.current_locale, chrome.runtime.id);
  const staleMessages = built.keys.filter(key => chrome.i18n.getMessage(key) !== built.getMessage(key));
  return {{ manifest, staleMessages }};
}})() : null"
        ))
    }
}
