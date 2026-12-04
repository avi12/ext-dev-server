//! Installing the add-on again, with what a reinstall would lose carried over it: the page worlds'
//! ledgers, the ranged downloads, the running jobs, the runtime state, the menus, the add-on's own
//! tabs and sidebar, and the host permissions the new build adds. The pages the install leaves
//! open are reloaded onto the new build.

use std::future::Future;

use serde_json::Value;

use crate::continuity::state::RuntimeState;
use crate::driver::rdp::documents::addon::{mark_open_pages, reload_outlived_pages};
use crate::driver::rdp::documents::page_world::{mark_installed, prepare_install};
use crate::driver::rdp::lifecycle::extension_tabs::{self, OwnTab};
use crate::driver::rdp::lifecycle::{host_access, menus, sidebar};
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::RdpClient;
use crate::error::Result;
use crate::extension::refresh::PageRefresh;

/// What was read from the running add-on, to be given to the one installed over it.
struct Carried {
    jobs: Option<Value>,
    state: Option<RuntimeState>,
    own_tabs: Vec<OwnTab>,
    sidebars: Vec<usize>,
    menus: Vec<Value>,
}

/// What could be read, or nothing after saying what is lost: no step here may stop an install.
pub(in crate::driver::rdp) fn or_warn<Read: Default>(read: Result<Read>, loss: &str) -> Read {
    read.unwrap_or_else(|error| {
        tracing::warn!("{loss}: {error}");
        Read::default()
    })
}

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
        or_warn(
            self.carry_downloads().await,
            "resume: downloads are left to the browser",
        );
        let connection = Connection::open(self.port).await?;
        prepare_install(&connection, loaded).await?;
        // Before the install, so the add-on's first content scripts already keep a ledger
        or_warn(
            self.isolated.load(&connection, loaded, true).await,
            "the content scripts will be swapped without a ledger",
        );
        let carried = self.take_over(&connection, loaded).await;
        let installed = install.await;
        // Even after a failed install, so no blank tab stays behind and the running add-on keeps
        // its menus
        or_warn(
            extension_tabs::reopen(&connection, carried.own_tabs).await,
            "the extension's tabs were not opened again",
        );
        or_warn(
            sidebar::reopen(&connection, &carried.sidebars).await,
            "the sidebar was not shown again",
        );
        or_warn(
            self.restore_menus(carried.menus).await,
            "the menus were not given back",
        );
        installed?;
        or_warn(
            reload_outlived_pages(self.port).await,
            "the pages left open were not reloaded",
        );
        let marked = mark_installed(&connection, loaded).await?;
        // The state first, which the jobs may rely on
        if let Some(state) = carried.state {
            or_warn(
                self.restore_state(&state).await,
                "the runtime state was not put back",
            );
        }
        if let Some(jobs) = carried.jobs {
            or_warn(
                self.restore_jobs(&jobs).await,
                "resume: the jobs were not started again",
            );
        }
        Ok(marked)
    }

    /// Before an install: reads what it would lose, and readies the browser for the new build.
    async fn take_over(&self, connection: &Connection, loaded: &PageRefresh) -> Carried {
        let jobs = or_warn(
            self.save_jobs(connection).await,
            "resume: the running jobs could not be read",
        );
        let state = or_warn(
            self.save_state(connection).await,
            "the runtime state could not be read",
        );
        or_warn(
            mark_open_pages(self.port).await,
            "the extension's open pages could not be marked",
        );
        let sidebars = or_warn(
            sidebar::list(connection).await,
            "the open sidebars could not be listed",
        );
        let own_tabs = or_warn(
            extension_tabs::list(connection).await,
            "the extension's open tabs could not be listed",
        );
        or_warn(
            host_access::grant_added(connection, &loaded.manifest).await,
            "the added host permissions were not granted",
        );
        let menus = or_warn(
            menus::clear(connection).await,
            "the stale menus were not cleared",
        );
        Carried {
            jobs,
            state,
            own_tabs,
            sidebars,
            menus,
        }
    }
}
