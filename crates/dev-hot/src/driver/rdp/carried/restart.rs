//! `[resume]` jobs started again after a reinstall. A late hook can't reach the listeners a
//! background already added, so the capture runs in each of the add-on's documents as it is
//! created, before its first script.

use serde_json::Value;

use crate::driver::rdp::browser::process_script::{self, Hook, Moment};
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::RdpClient;
use crate::driver::BrowserDriver;
use crate::error::Result;

const HOOK_NAME: &str = "job-capture";
const CAPTURE_URL: &str = "ext-dev-server-jobs.js";

impl RdpClient {
    /// Before an install: has the documents it makes record the messages starting jobs from their
    /// first script on, and reads the jobs the running background recorded as still running.
    pub(in crate::driver::rdp) async fn save_jobs(
        &self,
        connection: &mut Connection,
    ) -> Result<Option<Value>> {
        let Some(restart) = self.restart() else {
            return Ok(None);
        };
        let capture = restart.capture()?;
        let hook = Hook {
            name: HOOK_NAME,
            code: &capture,
            moment: Moment::RootInserted,
            matches: None,
            url: CAPTURE_URL,
        };
        process_script::load(connection, hook).await?;
        // The first install has no background to read
        self.evaluate_in_background(&restart.save()?).await
    }

    /// Hands the reinstalled background the `saved` jobs, once it is up.
    pub(in crate::driver::rdp) async fn restore_jobs(&self, saved: &Value) -> Result<()> {
        let Some(restart) = self.restart() else {
            return Ok(());
        };
        let is_empty = saved
            .get("requests")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        if is_empty {
            return Ok(());
        }
        let restore = restart.restore(saved)?;
        if let Some(restarted) = self.evaluate_woken(&restore).await? {
            tracing::info!("resume: started {restarted} job(s) again");
        }
        Ok(())
    }
}
