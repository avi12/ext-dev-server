//! What a client keeps of the project's `[resume]`: the downloads carried and the jobs started
//! again.

use std::sync::Arc;

use tokio::sync::OnceCell;

use crate::continuity::resume::{Cache, RestartSettings, ResumeSettings};
use crate::driver::rdp::{carried::carry, RdpClient};
use crate::error::Result;

/// Shared by every clone of a client.
#[derive(Debug, Default)]
pub(in crate::driver::rdp) struct Resume {
    restart: Option<RestartSettings>,
    cache: Option<Arc<Cache>>,
    carrying: OnceCell<()>,
}

impl RdpClient {
    /// Carries the downloads and starts the jobs again that `settings` names.
    #[must_use]
    pub fn resuming(mut self, settings: ResumeSettings) -> Self {
        let restart = settings
            .restart
            .is_enabled()
            .then(|| settings.restart.clone());
        let cache = settings
            .is_carrying()
            .then(|| Arc::new(Cache::new(settings)));
        self.resume = Arc::new(Resume {
            restart,
            cache,
            carrying: OnceCell::new(),
        });
        self
    }

    /// The jobs started again after a reinstall, if any.
    pub(in crate::driver::rdp) fn restart(&self) -> Option<&RestartSettings> {
        self.resume.restart.as_ref()
    }

    /// Starts holding the downloads, the first time it is asked.
    pub(in crate::driver::rdp) async fn carry_downloads(&self) -> Result<()> {
        let Some(cache) = &self.resume.cache else {
            return Ok(());
        };
        let starting = || carry::start(self.port, Arc::clone(cache));
        self.resume.carrying.get_or_try_init(starting).await?;
        Ok(())
    }
}
