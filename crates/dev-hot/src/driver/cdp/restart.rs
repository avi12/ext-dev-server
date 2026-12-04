//! Carries the extension's jobs across a reload, through the background.

use serde_json::Value;

use crate::driver::cdp::CdpClient;
use crate::driver::BrowserDriver;
use crate::error::Result;

impl CdpClient {
    /// The jobs running now, when the project has any started again.
    pub(super) async fn save_jobs(&self) -> Option<Value> {
        if !self.restart.is_enabled() {
            return None;
        }
        self.read_jobs().await.unwrap_or_else(|error| {
            tracing::warn!("The running jobs could not be saved, so none restarts: {error}");
            None
        })
    }

    async fn read_jobs(&self) -> Result<Option<Value>> {
        self.evaluate_in_background(&self.restart.save()?).await
    }

    /// Starts the `saved` jobs again in the reloaded background.
    pub(super) async fn restart_jobs(&self, saved: Option<Value>) {
        let Some(saved) = saved else {
            return;
        };
        match self.hand_over(&saved).await {
            Ok(Some(count)) if count.as_u64() != Some(0) => {
                tracing::info!("Started {count} running job(s) again after the reload");
            }
            Ok(_) => {}
            Err(error) => tracing::warn!("The running jobs could not be started again: {error}"),
        }
    }

    async fn hand_over(&self, saved: &Value) -> Result<Option<Value>> {
        self.evaluate_in_background(&self.restart.restore(saved)?)
            .await
    }
}
