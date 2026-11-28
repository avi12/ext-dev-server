//! What a client keeps of the project's `[resume]`: the jobs started again.

use std::sync::Arc;

use super::RdpClient;
use crate::resume::{RestartSettings, ResumeSettings};

/// Shared by every clone of a client.
#[derive(Debug, Default)]
pub(super) struct Resume {
    restart: Option<RestartSettings>,
}

impl RdpClient {
    /// Starts the jobs again that `settings` names.
    #[must_use]
    pub fn resuming(mut self, settings: ResumeSettings) -> Self {
        let restart = settings.restart.is_enabled().then_some(settings.restart);
        self.resume = Arc::new(Resume { restart });
        self
    }

    /// The jobs started again after a reinstall, if any.
    pub(super) fn restart(&self) -> Option<&RestartSettings> {
        self.resume.restart.as_ref()
    }
}
