//! Installing the add-on again, with what a reinstall would lose carried over it: the page worlds'
//! ledgers, the ranged downloads and the running jobs.

use std::future::Future;

use crate::driver::rdp::connection::Connection;
use crate::driver::rdp::page_world::{mark_installed, prepare_install};
use crate::driver::rdp::{extension_tabs, host_access, menus, RdpClient};
use crate::error::Result;
use crate::refresh::PageRefresh;

impl RdpClient {
    /// Runs `install`, which installs the add-on of `loaded` again however the browser gets its
    /// files. Firefox then starts the content scripts in every open tab itself, the page's own
    /// world included, so the copies already there are released first and the tabs are marked as
    /// handed the build, and the add-on's own tabs, which the install closes, are opened again.
    /// Returns how many tabs were marked.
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
        let own_tabs = extension_tabs::list(&mut connection)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!("the extension's open tabs could not be listed: {error}");
                None
            });
        if let Err(error) = host_access::grant_added(&mut connection, &loaded.manifest).await {
            tracing::warn!("the added host permissions were not granted: {error}");
        }
        let cleared_menus = menus::clear(&mut connection)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!("the stale menus were not cleared: {error}");
                Vec::new()
            });
        let installed = install.await;
        // Even after a failed install, so no blank tab stays behind
        if let Some(listed) = own_tabs {
            if let Err(error) = extension_tabs::reopen(&mut connection, &listed).await {
                tracing::warn!("the extension's tabs were not opened again: {error}");
            }
        }
        // Even after a failed install, so the running add-on keeps its menus
        if let Err(error) = self.restore_menus(cleared_menus).await {
            tracing::warn!("the menus were not given back: {error}");
        }
        installed?;
        let marked = mark_installed(&mut connection, loaded).await?;
        if let Some(saved) = saved {
            if let Err(error) = self.restore_jobs(&saved).await {
                tracing::warn!("resume: the jobs were not started again: {error}");
            }
        }
        Ok(marked)
    }
}
