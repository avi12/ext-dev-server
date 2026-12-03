//! The targets `/json/list` reports.

use std::fmt;

use serde::Deserialize;

const EXTENSION_URL_PREFIX: &str = "chrome-extension://";
const NEW_TAB_URL_SUFFIX: &str = "://newtab/";

/// The id of a CDP target, as `/json/list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(transparent)]
pub struct TargetId(pub String);

impl fmt::Display for TargetId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What a target is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TargetKind {
    /// A tab or an extension page.
    Page,
    /// A cross-site frame, such as an embed on another site.
    Iframe,
    /// A service worker, such as the extension's background.
    ServiceWorker,
    /// How an offscreen document is listed.
    BackgroundPage,
    /// Any other kind.
    #[serde(other)]
    Other,
}

impl TargetKind {
    /// Whether the target shows documents the content scripts could run on.
    pub const fn is_frame_host(self) -> bool {
        matches!(self, Self::Page | Self::Iframe)
    }
}

/// One entry of `/json/list`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdpTarget {
    /// The target id.
    pub id: TargetId,
    /// What the target is.
    #[serde(rename = "type")]
    pub kind: TargetKind,
    /// The target URL.
    #[serde(default)]
    pub url: String,
    /// The target's title, a tab's as its strip shows it.
    #[serde(default)]
    pub title: String,
    /// Where to open a session; missing when another client holds the target.
    #[serde(default)]
    pub web_socket_debugger_url: Option<String>,
}

impl CdpTarget {
    /// Where to open a session, when no other client holds the target.
    pub fn debugger_url(&self) -> Option<&str> {
        self.web_socket_debugger_url.as_deref()
    }

    /// Whether the target is served from `origin`, when one is known: a copy of the extension the
    /// profile installed itself is served from another.
    pub fn is_at(&self, origin: Option<&str>) -> bool {
        origin.is_none_or(|origin| self.url.starts_with(origin))
    }

    /// Whether the target is a new tab, which keeps the browser's address (`chrome://newtab/`,
    /// `edge://newtab/`) while showing the page of an extension that overrides it.
    pub fn is_new_tab(&self) -> bool {
        self.url.ends_with(NEW_TAB_URL_SUFFIX)
    }
}

/// Whether a target is an extension's service worker. The manifest names which script its
/// background runs, so only the worker itself can tell whether it is that one.
pub fn is_extension_worker(target: &CdpTarget) -> bool {
    target.kind == TargetKind::ServiceWorker && is_extension_target(target)
}

/// Whether a target is an extension's: its background, a page or a worker.
pub fn is_extension_target(target: &CdpTarget) -> bool {
    target.url.starts_with(EXTENSION_URL_PREFIX)
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::access::target::*;
    use crate::error::Result;

    #[test]
    fn a_new_tab_is_told_by_its_address() -> Result<()> {
        let list: Vec<CdpTarget> = serde_json::from_str(
            r#"[{"id":"1","type":"page","url":"chrome://newtab/"},
            {"id":"2","type":"page","url":"chrome://new-tab-page/"}]"#,
        )?;
        let flags: Vec<bool> = list.iter().map(CdpTarget::is_new_tab).collect();
        assert_eq!(flags, [true, false]);
        Ok(())
    }

    #[test]
    fn an_extension_worker_is_told_whatever_its_script_is_named() -> Result<()> {
        let list: Vec<CdpTarget> = serde_json::from_str(
            r#"[{"id":"1","type":"service_worker","url":"chrome-extension://a/js/sw.js"},
            {"id":"2","type":"service_worker","url":"https://www.youtube.com/background.js"},
            {"id":"3","type":"webview"}]"#,
        )?;
        let flags: Vec<bool> = list.iter().map(is_extension_worker).collect();
        assert_eq!(flags, [true, false, false]);
        assert_eq!(list.last().map(|item| item.kind), Some(TargetKind::Other));
        Ok(())
    }

    #[test]
    fn an_installed_copy_is_told_apart_by_its_origin() -> Result<()> {
        let list: Vec<CdpTarget> = serde_json::from_str(
            r#"[{"id":"1","type":"service_worker","url":"chrome-extension://dev/background.js"},
            {"id":"2","type":"service_worker","url":"chrome-extension://store/background.js"}]"#,
        )?;
        let origin = Some("chrome-extension://dev/");
        let flags: Vec<bool> = list.iter().map(|target| target.is_at(origin)).collect();
        assert_eq!(flags, [true, false]);
        Ok(())
    }
}
