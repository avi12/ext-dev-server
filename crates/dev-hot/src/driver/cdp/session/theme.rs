//! What the dev server asks the browser about a theme: the colors it paints with, and what a
//! relaunch needs from the browser it replaces.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::time::{sleep, Duration};

use crate::driver::cdp::protocol::{EvaluateParams, Method, NoParams};
use crate::driver::cdp::session::Session;
use crate::driver::cdp::{
    http, supervisor, CdpClient, CdpTarget, TargetId, TargetKind, CLOSE_PATH,
};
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
/// The frame Chrome's new tab page draws a theme's background picture in.
const NEW_TAB_BACKGROUND_FRAME: &str = "chrome-untrusted://new-tab-page/custom_background_image";
/// Edge's new tab page, whose own document draws the picture, listed under either address.
const EDGE_NEW_TAB_PAGES: [&str; 2] = ["edge://newtab", "https://ntp.msn.com/edge/ntp?"];
const BUILD_PLACEHOLDER: &str = "__BUILD__";
/// The picture's address is the same for every build of a theme, so a frame that already drew it
/// keeps the old one in its memory cache; a query naming this build makes it fetch the new one.
/// Dropping the inline style first reads the address the frame's own stylesheet gives.
const REFETCH_BACKGROUND: &str = r#"(() => {
  const picture = document.getElementById("image");
  if (!picture) return false;
  picture.style.backgroundImage = "";
  const { backgroundImage } = getComputedStyle(picture);
  picture.style.backgroundImage =
    backgroundImage.replaceAll(/\?([a-p]{32})/g, "?$1&build=__BUILD__");
  return true;
})()"#;
/// As `REFETCH_BACKGROUND`, for Edge: the picture sits in nested shadow roots, and the page writes
/// its address itself, so the build is added to what it wrote.
const REFETCH_EDGE_BACKGROUND: &str = r#"(() => {
  const find = root => {
    const picture = root.getElementById("backgroundImagePicture");
    if (picture) return picture;
    for (const { shadowRoot } of root.querySelectorAll("*")) {
      const nested = shadowRoot && find(shadowRoot);
      if (nested) return nested;
    }
    return null;
  };
  const picture = find(document);
  if (!picture) return false;
  const stamped = text =>
    text.replaceAll(/(\?[a-p]{32})(&build=\d+)?/g, "$1&build=__BUILD__");
  if (picture.getAttribute("src")) picture.src = stamped(picture.src);
  picture.style.backgroundImage = stamped(picture.style.backgroundImage);
  return true;
})()"#;

/// The script that makes `target` draw the theme's picture again, when it is one that draws it.
fn refetch_script(target: &CdpTarget) -> Option<&'static str> {
    if target.url.starts_with(NEW_TAB_BACKGROUND_FRAME) {
        return Some(REFETCH_BACKGROUND);
    }
    let is_edge_page = target.kind != TargetKind::ServiceWorker
        && EDGE_NEW_TAB_PAGES
            .iter()
            .any(|address| target.url.starts_with(address));
    is_edge_page.then_some(REFETCH_EDGE_BACKGROUND)
}

impl CdpClient {
    async fn browser_session(&self) -> Result<Session> {
        Session::open(&supervisor::browser_address(self.port).await?).await
    }

    /// Has every open new tab page draw the theme's background picture of the latest build, which
    /// the browser's own repaint leaves as it was; returns how many it reached. No page reloads.
    pub async fn refresh_theme_pictures(&self) -> Result<usize> {
        let build = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis());
        let targets = self.list_targets().await?;
        let mut reached = 0;
        for target in &targets {
            let (Some(script), Some(address)) = (refetch_script(target), target.debugger_url())
            else {
                continue;
            };
            let expression = script.replace(BUILD_PLACEHOLDER, &build.to_string());
            let mut session = Session::open(address).await?;
            let drawn = session
                .evaluated(&EvaluateParams::by_value(&expression))
                .await;
            session.close().await;
            let is_drawn = drawn?.value.and_then(|value| value.as_bool());
            reached += usize::from(is_drawn == Some(true));
        }
        Ok(reached)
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
        http::get(self.port, &format!("{CLOSE_PATH}{id}")).await?;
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
