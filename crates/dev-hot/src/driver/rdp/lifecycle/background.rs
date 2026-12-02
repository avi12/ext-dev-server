//! The reinstalled add-on's background, woken if its event page sleeps.

use std::time::Duration;

use serde_json::Value;
use tokio::time::sleep;

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::documents::addon::evaluate_in_addon;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::RdpClient;
use crate::error::{Error, Result};

/// Starts the temporary add-on's event page unless it runs; `false` for an add-on without a
/// background.
const WAKE_EXPRESSION: &str = r"(async () => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension?.manifest.background) return false;
  await extension.wakeupBackground?.();
  return true;
})()";
/// How often, and how many times, a woken add-on is asked for its background.
const BACKGROUND_DELAY: Duration = Duration::from_millis(100);
const BACKGROUND_ATTEMPTS: u32 = 50;

impl RdpClient {
    /// The value of `expression` in the add-on's background, waking it first; `None` for an
    /// add-on without one.
    pub(in crate::driver::rdp) async fn evaluate_woken(
        &self,
        expression: &str,
    ) -> Result<Option<Value>> {
        for _ in 0..BACKGROUND_ATTEMPTS {
            let mut connection = Connection::open(self.port).await?;
            let is_woken = value_in_parent(&mut connection, WAKE_EXPRESSION).await?;
            let has_background = is_woken == Value::Bool(true);
            if !has_background {
                return Ok(None);
            }
            if let Some(value) = evaluate_in_addon(&mut connection, expression).await? {
                return Ok(Some(value));
            }
            sleep(BACKGROUND_DELAY).await;
        }
        Err(Error::Protocol(
            "the add-on's background never came up".to_owned(),
        ))
    }
}
