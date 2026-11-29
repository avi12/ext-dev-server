//! What installing a theme again leaves as it was: its pictures keep their addresses from one
//! build to the next, so a window can go on drawing the one it decoded earlier.

use crate::driver::rdp::connection::Connection;
use crate::driver::rdp::process_script::parent_console;
use crate::driver::rdp::{evaluate_awaited, field, RdpClient};
use crate::error::{Error, Result};

/// Runs in the parent process. Every browser window lets go of the theme's pictures for a frame,
/// drops them from its image cache and takes them back, which fetches them again.
const REDRAW_PICTURES: &str = r#"(async () => {
  const PICTURES = ["--lwt-header-image", "--lwt-additional-images"];
  const tools = Cc["@mozilla.org/image/tools;1"].getService(Ci.imgITools);
  await Promise.all([...Services.wm.getEnumerator("navigator:browser")].map(async window => {
    const { style } = window.document.documentElement;
    const shown = PICTURES
      .map(name => [name, style.getPropertyValue(name)])
      .filter(([, value]) => value);
    if (!shown.length) return;
    for (const [name] of shown) style.setProperty(name, "none");
    // A minimized window draws no frames, so the wait is bounded
    await new Promise(drawn => {
      window.setTimeout(drawn, 500);
      window.requestAnimationFrame(() => window.requestAnimationFrame(drawn));
    });
    for (const owner of [null, window.document]) {
      tools.getImgCacheForDocument(owner).clearCache(false);
    }
    for (const [name, value] of shown) style.setProperty(name, value);
  }));
})()"#;

impl RdpClient {
    /// Has every browser window draw the pictures of the theme just installed.
    pub(super) async fn redraw_theme_pictures(&self) -> Result<()> {
        let mut connection = Connection::open(self.port).await?;
        let console = parent_console(&mut connection).await?;
        let reply = evaluate_awaited(&mut connection, &console, REDRAW_PICTURES).await?;
        if let Some(thrown) = field(&reply, "exceptionMessage") {
            return Err(Error::Protocol(thrown.to_owned()));
        }
        Ok(())
    }
}
