//! Whether the browser really took a theme: it writes the theme pack it built beside the theme's
//! files, and its colors stylesheet names the theme's colors.

use std::path::Path;
use std::time::Duration;

use dev_hot::driver::cdp::CdpClient;
use tokio::time::Instant;

use crate::browser::startup::Backoff;

const THEME_PACK: &str = "Cached Theme.pak";
const REPAINT_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(250);

async fn is_painting(client: &CdpClient, declarations: &[String]) -> bool {
    if declarations.is_empty() {
        return true;
    }
    match client.theme_stylesheet().await {
        Ok(stylesheet) => declarations
            .iter()
            .all(|declaration| stylesheet.contains(declaration.as_str())),
        Err(error) => {
            tracing::debug!("the browser's colors could not be read: {error}");
            false
        }
    }
}

/// Waits for the browser to have built the theme in `directory`, a folder no earlier load used,
/// and to paint `declarations`; false when it didn't in time.
pub(super) async fn is_repainted(
    client: &CdpClient,
    directory: &Path,
    declarations: &[String],
) -> bool {
    let deadline = Instant::now() + REPAINT_TIMEOUT;
    let mut backoff = Backoff::new(POLL_INTERVAL);
    loop {
        let is_built = tokio::fs::try_exists(directory.join(THEME_PACK))
            .await
            .unwrap_or(false);
        let is_repainted = is_built && is_painting(client, declarations).await;
        if is_repainted {
            return true;
        }
        let is_out_of_time = Instant::now() >= deadline;
        if is_out_of_time {
            return false;
        }
        backoff.wait().await;
    }
}
