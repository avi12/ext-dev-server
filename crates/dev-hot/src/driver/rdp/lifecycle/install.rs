//! Installing an unpacked extension as a temporary add-on.

use std::pin::pin;
use std::time::Duration;

use serde_json::json;
use tokio::time::timeout;

use crate::driver::rdp::lifecycle::own_addon;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::wire::replies::{Installed, Root};
use crate::driver::rdp::{RdpClient, ROOT_ACTOR};
use crate::error::{Error, Result};

/// Firefox answers an install only once the add-on has started, and one that just started holds
/// that back until its own startup is far enough along: Firefox for Android with fresh app data
/// has taken 3 to 5 seconds on a booted emulator and 10 to 16 on one that had just booted.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long an install runs before the wait is reported.
const SLOW_INSTALL_NOTICE: Duration = Duration::from_secs(5);

impl RdpClient {
    /// Installs the unpacked extension at `addon_path`, a path as the browser's own file system
    /// names it, as a temporary add-on; an installed one with the same id is replaced. Returns its
    /// id.
    pub async fn install_temporary_addon(&self, addon_path: &str) -> Result<String> {
        let connection = Connection::open(self.port).await?;
        let root: Root = connection
            .query(json!({ "to": ROOT_ACTOR, "type": "getRoot" }))
            .await?;
        let addons = root.addons_actor;
        let install = json!({
            "to": addons,
            "type": "installTemporaryAddon",
            "addonPath": addon_path,
        });
        // Asked once: a second install while the first is pending would only queue behind it
        let mut installing = pin!(connection.request_within(INSTALL_TIMEOUT, install));
        let reply = match timeout(SLOW_INSTALL_NOTICE, &mut installing).await {
            Ok(reply) => reply,
            Err(_elapsed) => {
                tracing::warn!(
                    "Firefox is still installing the extension, still waiting (up to {} seconds)",
                    INSTALL_TIMEOUT.as_secs()
                );
                installing.await
            }
        };
        let reply = reply.map_err(|error| match error {
            Error::Timeout(_) => Error::Timeout("Firefox to install the extension"),
            other => other,
        })?;
        let installed: Installed = serde_json::from_value(reply)?;
        let id = installed.addon.id;
        own_addon::remember(&connection, &id).await?;
        Ok(id)
    }
}
