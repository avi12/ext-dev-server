//! Carries what a reload would end across it, through the background: the extension's jobs, and
//! its offscreen document.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::driver::cdp::CdpClient;
use crate::driver::BrowserDriver;
use crate::error::Result;
use crate::extension::refresh::PageRefresh;

const OFFSCREEN_PERMISSION: &str = "offscreen";
/// What the open offscreen document was made with, as the background's hooks kept it.
const SAVE_OFFSCREEN: &str = r"(async () => {
  const details = globalThis.__devOffscreen;
  if (!details) return null;
  const open = await chrome.runtime.getContexts({ contextTypes: ['OFFSCREEN_DOCUMENT'] });
  return open.length ? details : null;
})()";
/// Makes the document again, unless the reloaded background does so itself: it gets a moment to,
/// since an extension may only have one.
const RESTORE_OFFSCREEN: &str = r"(async details => {
  await new Promise(resolve => setTimeout(resolve, 1000));
  const open = await chrome.runtime.getContexts({ contextTypes: ['OFFSCREEN_DOCUMENT'] });
  if (open.length) return false;
  await chrome.offscreen.createDocument(details);
  return true;
})";

/// The parameters of `offscreen.createDocument`.
#[derive(Debug, Deserialize, Serialize)]
pub(super) struct OffscreenDocument {
    url: String,
    reasons: Vec<String>,
    justification: String,
}

impl CdpClient {
    /// The offscreen document open now, when `loaded` may have one and the background made it
    /// while the dev server watched.
    pub(super) async fn save_offscreen(&self, loaded: &PageRefresh) -> Option<OffscreenDocument> {
        if !loaded.is_permitted(OFFSCREEN_PERMISSION) {
            return None;
        }
        let read = async {
            let details = self.evaluate_in_background(SAVE_OFFSCREEN).await?;
            let details = details.map(serde_json::from_value).transpose()?;
            Result::Ok(details.flatten())
        };
        read.await.unwrap_or_else(|error| {
            tracing::warn!("The offscreen document will not be made again: {error}");
            None
        })
    }

    /// Makes the `saved` offscreen document again in the reloaded extension.
    pub(super) async fn restore_offscreen(&self, saved: Option<OffscreenDocument>) {
        let Some(saved) = saved else {
            return;
        };
        let restore = async {
            let expression = format!("{RESTORE_OFFSCREEN}({})", serde_json::to_string(&saved)?);
            self.evaluate_in_background(&expression).await
        };
        match restore.await {
            Ok(Some(Value::Bool(true))) => tracing::info!("Made {} again", saved.url),
            Ok(_) => {}
            Err(error) => tracing::warn!("{} was not made again: {error}", saved.url),
        }
    }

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
