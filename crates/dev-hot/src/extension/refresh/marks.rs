//! The expressions a document is handed: the stylesheets put in place, and the mark on `<html>`
//! telling which build it already has.

use crate::error::Result;
use crate::extension::refresh::script::{hash_of, Script};
use crate::extension::refresh::PageRefresh;

const DEV_STYLE_ATTRIBUTE: &str = "data-ext-dev-style";

/// On `<html>`, so every world of a document reads the one mark.
const DEV_BUILD_ATTRIBUTE: &str = "data-ext-dev-build";

/// The extension's own stylesheets stay as loaded, so each rebuilt one comes as a `<style>` tagged
/// with its file and replaced in place on the next rebuild.
pub(super) fn style_expression(style_sheets: &[&(String, String)]) -> Result<String> {
    let sheets = serde_json::to_string(style_sheets)?;
    Ok(format!(
        r#"(() => {{
  for (const [file, text] of {sheets}) {{
    const selector = 'style[{DEV_STYLE_ATTRIBUTE}="' + CSS.escape(file) + '"]';
    const elStyle = document.querySelector(selector) ?? document.documentElement.appendChild(document.createElement("style"));
    elStyle.setAttribute("{DEV_STYLE_ATTRIBUTE}", file);
    elStyle.textContent = text;
  }}
}})()"#
    ))
}

impl PageRefresh {
    /// Puts the stylesheets of `files` in place.
    pub fn style_expression_for(&self, files: &[&str]) -> Result<String> {
        let chosen: Vec<_> = self
            .style_sheets
            .iter()
            .filter(|(file, _)| files.contains(&file.as_str()))
            .collect();
        style_expression(&chosen)
    }

    /// Identifies what a document was handed.
    fn stamp(&self) -> u64 {
        self.stamp_with(&self.isolated_scripts)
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
        let stamp = self.stamp_with(&[]);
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
