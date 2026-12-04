//! What the browser itself localized as it loaded the extension, brought to the rebuilt messages
//! where an API or the document allows: `__MSG_` in stylesheets, the titles the manifest gives
//! the toolbar button and sidebar, command descriptions (Firefox), and menus the new background
//! creates again.

use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use crate::extension::refresh::{PageRefresh, I18N_FACTORY};

/// How a stylesheet or manifest string names a message.
const MESSAGE_PREFIX: &str = "__MSG_";

/// Called with a text and the messages to use where the world has no extension API (`null`
/// leaves them): its `__MSG_name__` placeholders resolved.
pub(super) const LOCALIZE_FUNCTION: &str = r"((text, fallback) => text.replace(/__MSG_([\w@]+?)__/g, (whole, name) => (globalThis.chrome?.i18n ?? fallback)?.getMessage(name) ?? whole))";

/// In an extension page, adopts over each linked stylesheet of `sheets` its text with the
/// messages of now, since the browser serves the file with the loaded ones. Adopted sheets come
/// after the document's, so each rule wins over its own earlier self.
const ADOPT_FUNCTION: &str = r#"((sheets, localize) => {
  if (!globalThis.document || !location.protocol.endsWith("extension:")) return;
  const apply = () => {
    const linked = new Set([...document.querySelectorAll('link[rel="stylesheet"]')].map(link => new URL(link.href).pathname.slice(1)));
    const adopted = sheets.filter(([file]) => linked.has(file)).map(([file, text]) => {
      const sheet = new CSSStyleSheet({ baseURL: new URL("/" + file, location.href).href });
      sheet.replaceSync(localize(text, null));
      sheet.isDevMessages = true;
      return sheet;
    });
    document.adoptedStyleSheets = [...document.adoptedStyleSheets.filter(sheet => !sheet.isDevMessages), ...adopted];
  };
  apply();
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", apply, { once: true });
})"#;

/// Brings the browser's own UI to the messages of `built`: each string the manifest gives one of
/// them is set where it still shows the loaded or the previous build's resolution, so one the
/// extension set itself stays. Menus are the extension's to create; creating one again updates it,
/// where the browser would refuse its id and keep the old title.
const BROWSER_UI_FUNCTION: &str = r"((api, templates, built, previous) => {
  for (const menus of [api.contextMenus, api.menus, globalThis.browser?.menus]) {
    const create = menus?.create;
    if (!create || create.isDevUpsert) continue;
    const upsert = (properties, done) => create.call(menus, properties, () => {
      if (api.runtime.lastError && properties.id !== undefined) {
        const { id, ...changes } = properties;
        menus.update(id, changes, done);
        return;
      }
      done?.();
    });
    upsert.isDevUpsert = true;
    menus.create = upsert;
  }
  const resolve = (messages, template) => template.replace(/__MSG_([\w@]+?)__/g, (whole, name) => messages.getMessage(name));
  const loaded = api.runtime.getManifest();
  const follow = async (template, shownByLoaded, read, write) => {
    if (!template?.includes('__MSG_')) return;
    const next = resolve(built, template);
    const shown = await read();
    const isOwn = ![shownByLoaded, previous && resolve(previous, template), next].includes(shown);
    if (!isOwn && shown !== next) await write(next);
  };
  const titled = [
    [api.action ?? api.browserAction, templates.action, (loaded.action ?? loaded.browser_action)?.default_title ?? loaded.name],
    [globalThis.browser?.sidebarAction, templates.sidebar, loaded.sidebar_action?.default_title ?? loaded.name]
  ];
  for (const [owner, template, shownByLoaded] of titled) {
    if (!owner?.setTitle) continue;
    follow(template, shownByLoaded, () => owner.getTitle({}), title => owner.setTitle({ title })).catch(() => {});
  }
  const commands = globalThis.browser?.commands;
  if (!commands?.update) return;
  for (const [name, template] of templates.commands) {
    const read = async () => (await commands.getAll()).find(command => command.name === name)?.description;
    follow(template, loaded.commands?.[name]?.description, read, description => commands.update({ name, description })).catch(() => {});
  }
})";

#[derive(Default, Deserialize)]
#[serde(default)]
struct Titled<'manifest> {
    default_title: Option<&'manifest str>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Command<'manifest> {
    description: Option<&'manifest str>,
}

/// The manifest's strings the browser shows in its own UI.
#[derive(Default, Deserialize)]
#[serde(default)]
struct UiManifest<'manifest> {
    #[serde(borrow)]
    name: Option<&'manifest str>,
    #[serde(borrow)]
    action: Option<Titled<'manifest>>,
    #[serde(borrow)]
    browser_action: Option<Titled<'manifest>>,
    #[serde(borrow)]
    sidebar_action: Option<Titled<'manifest>>,
    #[serde(borrow)]
    commands: std::collections::BTreeMap<&'manifest str, Command<'manifest>>,
}

fn titled(entry: Option<Titled<'_>>) -> Option<&str> {
    entry.and_then(|entry| entry.default_title)
}

/// The templates [`BROWSER_UI_FUNCTION`] takes, from the built `manifest`.
fn templates(manifest: &Value) -> Value {
    let manifest = UiManifest::deserialize(manifest).unwrap_or_default();
    // A button or sidebar without a title of its own shows the name
    let action = titled(manifest.action.or(manifest.browser_action)).or(manifest.name);
    let sidebar = titled(manifest.sidebar_action).or(manifest.name);
    let commands: Vec<(&str, &str)> = manifest
        .commands
        .iter()
        .filter_map(|(name, command)| Some((*name, command.description?)))
        .collect();
    serde_json::json!({ "action": action, "sidebar": sidebar, "commands": commands })
}

fn read_localized(output_directory: &Path, file: &str) -> Option<(String, String)> {
    let text = std::fs::read_to_string(output_directory.join(file)).ok()?;
    text.contains(MESSAGE_PREFIX)
        .then(|| (file.to_owned(), text))
}

/// Whether a stylesheet names a message.
pub(super) fn is_localized(text: &str) -> bool {
    text.contains(MESSAGE_PREFIX)
}

impl PageRefresh {
    /// The content stylesheets that name a message, which change with the messages.
    pub fn localized_content_sheets(&self) -> impl Iterator<Item = &str> {
        self.style_sheets
            .iter()
            .filter(|(_, text)| is_localized(text))
            .map(|(file, _)| file.as_str())
    }

    /// Statements that bring the context they run in, after `chrome.i18n` answers from `built`
    /// (a variable holding the build's messages), to this build's messages beyond `getMessage`:
    /// an extension page's stylesheets and the browser UI the context can set. `previous` is the
    /// expression of the messages it showed until now.
    pub(super) fn localized_statements(&self, previous: &str) -> serde_json::Result<String> {
        let mut files: Vec<&str> = self
            .pages
            .iter()
            .flat_map(|page| page.stylesheets.iter().map(String::as_str))
            .collect();
        files.sort_unstable();
        files.dedup();
        let sheets: Vec<(String, String)> = files
            .into_iter()
            .filter_map(|file| read_localized(&self.output_directory, file))
            .collect();
        let sheets = serde_json::to_string(&sheets)?;
        let templates = serde_json::to_string(&templates(&self.manifest))?;
        let statements = format!(
            "{ADOPT_FUNCTION}({sheets}, {LOCALIZE_FUNCTION}); {BROWSER_UI_FUNCTION}(api, {templates}, built, {previous});"
        );
        Ok(statements.replace('\n', " "))
    }

    /// The build's messages in the page's own world, which has no `chrome.i18n`: those of the
    /// page's language, the nearest it can tell of the browser's.
    pub(super) fn page_messages_expression(&self) -> serde_json::Result<String> {
        let locales = serde_json::to_string(self.locales())?;
        let default_locale = serde_json::to_string(&self.default_locale())?;
        let factory = I18N_FACTORY.replace('\n', " ");
        Ok(format!(
            r#"{factory}({locales}, {default_locale}, navigator.language.replace("-", "_"), "")"#
        ))
    }

    /// Has the stylesheets handed out from now on resolve their messages after `override_of_i18n`
    /// ran in their world.
    pub fn set_message_override(&mut self, override_of_i18n: &str) {
        self.message_override = Some(Arc::from(override_of_i18n));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::extension::refresh::localized::templates;

    #[test]
    fn a_button_without_a_title_shows_the_name() {
        let manifest = json!({
            "name": "__MSG_name__",
            "action": {},
            "sidebar_action": { "default_title": "__MSG_side__" },
            "commands": { "go": { "description": "__MSG_go__" }, "_execute_action": {} },
        });
        let expected = json!({
            "action": "__MSG_name__",
            "sidebar": "__MSG_side__",
            "commands": [["go", "__MSG_go__"]],
        });
        assert_eq!(templates(&manifest), expected);
    }
}
