//! `[resume]` jobs started again after a reinstall. A late hook can't reach the listeners a
//! background already added, so the capture runs in each of the add-on's documents as it is
//! created, before its first script.

use std::time::Duration;

use serde_json::Value;
use tokio::time::sleep;

use crate::driver::rdp::addon::evaluate_in_addon;
use crate::driver::rdp::connection::Connection;
use crate::driver::rdp::process_script::{self, Hook, Moment};
use crate::driver::rdp::RdpClient;
use crate::driver::BrowserDriver;
use crate::error::Result;

const HOOK_NAME: &str = "job-capture";
const CAPTURE_URL: &str = "ext-dev-server-jobs.js";
/// How often, and how many times, a just installed add-on is asked for its background.
const BACKGROUND_DELAY: Duration = Duration::from_millis(100);
const BACKGROUND_ATTEMPTS: u32 = 50;

impl RdpClient {
    /// Before an install: has the documents it makes record the messages starting jobs from their
    /// first script on, and reads the jobs the running background recorded as still running.
    pub(super) async fn save_jobs(&self, connection: &mut Connection) -> Result<Option<Value>> {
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
    pub(super) async fn restore_jobs(&self, saved: &Value) -> Result<()> {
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
        for _ in 0..BACKGROUND_ATTEMPTS {
            let mut connection = Connection::open(self.port).await?;
            if let Some(restarted) = evaluate_in_addon(&mut connection, &restore).await? {
                tracing::info!("resume: started {restarted} job(s) again");
                return Ok(());
            }
            sleep(BACKGROUND_DELAY).await;
        }
        tracing::warn!("resume: the reinstalled background never came up to take its jobs");
        Ok(())
    }
}
