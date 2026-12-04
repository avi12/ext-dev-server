//! The expressions a document is handed: the stylesheets put in place, and the mark on `<html>`
//! telling which build it already has.

use std::sync::{Arc, OnceLock};

use crate::error::Result;
use crate::extension::refresh::localized::{is_localized, LOCALIZE_FUNCTION};
use crate::extension::refresh::script::{hash_of, Script};
use crate::extension::refresh::PageRefresh;

const DEV_STYLE_ATTRIBUTE: &str = "data-ext-dev-style";

/// On `<html>`, so every world of a document reads the one mark.
const DEV_BUILD_ATTRIBUTE: &str = "data-ext-dev-build";

/// The extension's own stylesheets stay as loaded, so each rebuilt one comes as a `<style>` tagged
/// with its file and replaced in place on the next rebuild.
pub(super) fn style_expression<'sheet>(
    style_sheets: impl IntoIterator<Item = &'sheet (String, Arc<str>)>,
    page_messages: Option<&str>,
) -> Result<String> {
    let page_messages = page_messages.unwrap_or("null");
    let sheets: Vec<(&str, &str)> = style_sheets
        .into_iter()
        .map(|(file, text)| (file.as_str(), &**text))
        .collect();
    let sheets = serde_json::to_string(&sheets)?;
    Ok(format!(
        r#"(() => {{
  const messages = {page_messages};
  for (const [file, text] of {sheets}) {{
    const selector = 'style[{DEV_STYLE_ATTRIBUTE}="' + CSS.escape(file) + '"]';
    const elStyle = document.querySelector(selector) ?? document.documentElement.appendChild(document.createElement("style"));
    elStyle.setAttribute("{DEV_STYLE_ATTRIBUTE}", file);
    elStyle.textContent = {LOCALIZE_FUNCTION}(text, messages);
  }}
}})()"#
    ))
}

/// The marks of a refresh, hashed from every script's text on first use rather than per frame.
/// Equal whatever they hold, as they follow from the rest of the refresh.
#[derive(Debug, Clone, Default)]
pub struct Stamps {
    handed: OnceLock<u64>,
    installed: OnceLock<u64>,
}

impl PartialEq for Stamps {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for Stamps {}

impl PageRefresh {
    /// Puts the stylesheets of `files` in place.
    pub fn style_expression_for(&self, files: &[&str]) -> Result<String> {
        let chosen: Vec<&(String, Arc<str>)> = self
            .style_sheets
            .iter()
            .filter(|(file, _)| files.contains(&file.as_str()))
            .collect();
        let is_naming_messages = chosen.iter().any(|(_, text)| is_localized(text));
        let page_messages = is_naming_messages
            .then(|| self.page_messages_expression())
            .transpose()?;
        let styles = style_expression(chosen, page_messages.as_deref())?;
        // The world may not have run a script that carries the override
        Ok(match &self.message_override {
            Some(override_of_i18n) if is_naming_messages => format!("{override_of_i18n};{styles}"),
            _ => styles,
        })
    }

    /// Identifies what a document was handed.
    fn stamp(&self) -> u64 {
        *self
            .stamps
            .handed
            .get_or_init(|| self.stamp_with(&self.isolated_scripts))
    }

    /// The stamp of this refresh handed with `isolated_scripts` as its isolated scripts.
    fn stamp_with(&self, isolated_scripts: &[Script]) -> u64 {
        hash_of(&(
            &self.style_expression,
            &self.page_scripts,
            isolated_scripts,
            &self.injected_scripts,
        ))
    }

    /// Marks a document as handed `without_isolated()` of this refresh, which is what a browser
    /// that starts every content script in the open tabs as it installs the extension (Firefox)
    /// did for it.
    pub fn installed_mark_expression(&self) -> String {
        let stamp = *self.stamps.installed.get_or_init(|| self.stamp_with(&[]));
        format!(r#"document.documentElement.setAttribute("{DEV_BUILD_ATTRIBUTE}", "{stamp}")"#)
    }

    /// True in a document that has run its own content scripts and was not handed this refresh: one
    /// swapped earlier would otherwise be retired by the older script still to start.
    pub fn is_stale_expression(&self) -> String {
        let stamp = self.stamp();
        format!(
            r#"document.readyState !== "loading" && document.documentElement.getAttribute("{DEV_BUILD_ATTRIBUTE}") !== "{stamp}""#
        )
    }

    /// Marks a document as handed this refresh.
    pub fn mark_expression(&self) -> String {
        let stamp = self.stamp();
        format!(r#"document.documentElement.setAttribute("{DEV_BUILD_ATTRIBUTE}", "{stamp}")"#)
    }
}
