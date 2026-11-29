//! Whether the browser really took a theme: it writes the theme pack it built beside the theme's
//! files, and its colors stylesheet names the theme's colors.

use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime};

use dev_hot::driver::cdp::CdpClient;
use tokio::time::{sleep, Instant};

const THEME_PACK: &str = "Cached Theme.pak";
const REPAINT_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// File times are coarser than the clock the load is timed with.
const FILE_TIME_SLACK: Duration = Duration::from_millis(100);

/// Removes the pack an earlier browser left beside the theme: one that starts on it keeps it mapped
/// and never writes the next one, so no later repaint could be confirmed.
pub(super) fn discard_pack(directory: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(directory.join(THEME_PACK)) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn is_pack_written_since(directory: &Path, since: SystemTime) -> bool {
    let written =
        std::fs::metadata(directory.join(THEME_PACK)).and_then(|metadata| metadata.modified());
    let earliest = since.checked_sub(FILE_TIME_SLACK).unwrap_or(since);
    written.is_ok_and(|written| written >= earliest)
}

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

/// Waits for the browser to have built the theme in `directory` since `since` and to paint
/// `declarations`; false when it didn't in time.
pub(super) async fn is_repainted(
    client: &CdpClient,
    directory: &Path,
    declarations: &[String],
    since: SystemTime,
) -> bool {
    let deadline = Instant::now() + REPAINT_TIMEOUT;
    loop {
        let is_repainted =
            is_pack_written_since(directory, since) && is_painting(client, declarations).await;
        if is_repainted {
            return true;
        }
        let is_out_of_time = Instant::now() >= deadline;
        if is_out_of_time {
            return false;
        }
        sleep(POLL_INTERVAL).await;
    }
}
