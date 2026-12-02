//! What the dev server asks the browser about a theme: taking a build, the colors it paints with,
//! and what a relaunch needs from the browser it replaces.

use std::path::Path;

use serde_json::{json, Value};
use tokio::time::{sleep, Duration};

use crate::driver::cdp::protocol::{EvaluateParams, Method, NoParams};
use crate::driver::cdp::session::Session;
use crate::driver::cdp::{access::http, supervisor, CdpClient, TargetId, TargetKind, CLOSE_PATH};
use crate::error::{Error, Result};

/// The browser's own stylesheet of the colors its window paints with, an installed theme's
/// included. Edge serves it under its own scheme.
const COLORS_ADDRESS: &str = "chrome://theme/colors.css?sets=ui,chrome";
const COLORS_PATH: &str = "://theme/colors.css";
const COLORS_TEXT: &str = "document.body?.innerText ?? ''";
const COLOR_PROPERTY: &str = "--color-";
const READ_ATTEMPTS: u32 = 20;
const READ_INTERVAL: Duration = Duration::from_millis(50);
/// Pages a relaunched browser can't open again, or has no use for.
const UNRESTORABLE_PREFIXES: [&str; 2] = ["devtools://", "chrome-extension://"];

impl CdpClient {
    async fn browser_session(&self) -> Result<Session> {
        Session::open(&supervisor::browser_address(&self.endpoint).await?).await
    }

    /// Loads the theme in `directory`, which replaces the one the browser shows; returns its id.
    pub async fn load_theme(&self, directory: &Path) -> Result<String> {
        self.loader.load_from(directory).await
    }

    /// Uninstalls a theme another one replaced.
    pub async fn uninstall_theme(&self, id: &str) -> Result<()> {
        self.loader.uninstall(id).await
    }

    /// The stylesheet of the colors the browser paints its window with, read in a background tab
    /// that is closed again: only a page in a window sees that window's theme.
    pub async fn theme_stylesheet(&self) -> Result<String> {
        let mut browser = self.browser_session().await?;
        let parameters = json!({ "url": COLORS_ADDRESS, "background": true });
        let created = browser.call(Method::TargetCreateTarget, &parameters).await;
        browser.close().await;
        let id = created?
            .get("targetId")
            .and_then(Value::as_str)
            .map(|id| TargetId(id.to_owned()))
            .ok_or_else(|| Error::Protocol("the browser opened no page".to_owned()))?;
        let stylesheet = self.stylesheet_in(&id).await;
        http::get(&self.endpoint, &format!("{CLOSE_PATH}{id}")).await?;
        stylesheet
    }

    async fn stylesheet_in(&self, id: &TargetId) -> Result<String> {
        let targets = self.list_targets().await?;
        let url = targets
            .iter()
            .find(|target| &target.id == id)
            .and_then(|target| target.debugger_url())
            .ok_or_else(|| Error::Protocol("the colors page can't be reached".to_owned()))?;
        let mut page = Session::open(url).await?;
        for _ in 0..READ_ATTEMPTS {
            let text = page
                .evaluated(&EvaluateParams::by_value(COLORS_TEXT))
                .await?
                .value;
            let text = text.as_ref().and_then(Value::as_str).unwrap_or_default();
            if text.contains(COLOR_PROPERTY) {
                let stylesheet = text.to_owned();
                page.close().await;
                return Ok(stylesheet);
            }
            sleep(READ_INTERVAL).await;
        }
        page.close().await;
        Err(Error::Timeout("the browser's colors"))
    }

    /// The addresses of the open tabs a new browser could show again, oldest first.
    pub async fn open_tab_addresses(&self) -> Result<Vec<String>> {
        let targets = self.list_targets().await?;
        Ok(targets
            .into_iter()
            .filter(|target| target.kind == TargetKind::Page)
            .map(|target| target.url)
            .filter(|url| is_restorable(url))
            // The listing runs from the newest tab
            .rev()
            .collect())
    }

    /// Asks the browser to close itself, as quitting it by hand would.
    pub async fn close_browser(&self) -> Result<()> {
        let mut browser = self.browser_session().await?;
        browser.call(Method::BrowserClose, &NoParams {}).await?;
        browser.close().await;
        Ok(())
    }
}

fn is_restorable(url: &str) -> bool {
    !url.contains(COLORS_PATH)
        && !UNRESTORABLE_PREFIXES
            .iter()
            .any(|prefix| url.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::session::theme::is_restorable;

    #[test]
    fn only_pages_a_new_browser_can_show_are_restored() {
        assert!(is_restorable("https://example.com/"));
        assert!(is_restorable("chrome://newtab/"));
        assert!(!is_restorable("edge://theme/colors.css?sets=ui,chrome"));
        assert!(!is_restorable("devtools://devtools/bundled/inspector.html"));
        assert!(!is_restorable("chrome-extension://abc/page.html"));
    }
}
