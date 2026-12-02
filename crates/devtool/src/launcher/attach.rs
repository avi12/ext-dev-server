//! `devtool dev --attach`: the rebuild loop on a browser the dev server didn't launch, until that
//! browser closes or Ctrl+C. Stopping disconnects and leaves the browser as it is.

use crate::browser::{chromium, firefox, Browser, Launch};
use crate::error::Result;
use crate::launcher::{log_event, Session};

pub(super) async fn serve(session: Session, launch: Launch<'_>) -> Result<()> {
    let browser = launch.browser;
    let is_firefox = browser == Browser::Firefox;
    if is_firefox {
        let driver = firefox::attach(launch).await?;
        let watched = driver.clone();
        let closed = async move {
            watched.wait_closed().await.ok();
        };
        Box::pin(session.serve(browser, closed, driver)).await;
    } else {
        let (bridge, client) = chromium::attach(launch).await?;
        Box::pin(session.serve(browser, bridge.closed(), client)).await;
    }
    log_event(&format!(
        "Dev server stopped - {} keeps running",
        browser.name()
    ));
    Ok(())
}
