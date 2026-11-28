//! Installing the add-on again, with what a reinstall would lose carried over it: the page worlds'
//! ledgers, the ranged downloads and the running jobs.

use std::future::Future;

use crate::driver::rdp::connection::Connection;
use crate::driver::rdp::page_world::{mark_installed, prepare_install};
use crate::driver::rdp::RdpClient;
use crate::error::Result;
use crate::refresh::PageRefresh;

impl RdpClient {
    /// Runs `install`, which installs the add-on of `loaded` again however the browser gets its
    /// files. Firefox then starts the content scripts in every open tab itself, the page's own
    /// world included, so the copies already there are released first and the tabs are marked as
    /// handed the build. Returns how many were.
    pub async fn reinstall(
        &self,
        loaded: &PageRefresh,
        install: impl Future<Output = Result<()>> + Send,
    ) -> Result<usize> {
        if let Err(error) = self.carry_downloads().await {
            tracing::warn!("resume: downloads are left to the browser: {error}");
        }
        let mut connection = Connection::open(self.port).await?;
        prepare_install(&mut connection, loaded).await?;
        let saved = self
            .save_jobs(&mut connection)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!("resume: the running jobs could not be read: {error}");
                None
            });
        install.await?;
        let marked = mark_installed(&mut connection, loaded).await?;
        if let Some(saved) = saved {
            if let Err(error) = self.restore_jobs(&saved).await {
                tracing::warn!("resume: the jobs were not started again: {error}");
            }
        }
        Ok(marked)
    }
}
