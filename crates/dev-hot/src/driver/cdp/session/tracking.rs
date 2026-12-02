//! Shutting down what a content script copy left running in one world: from the world's ledger
//! (`driver::ledger`) when it keeps one, which every world the dev server starts a copy in does,
//! else by scanning the world for it. A world the extension started itself, before the dev server
//! swapped anything into it, has no ledger, so the scan stays as the fallback.

use serde_json::Value;

use crate::driver::cdp::session::Session;
use crate::driver::ledger;
use crate::error::Result;
use crate::extension::content_scripts::World;
use crate::extension::refresh::PageRefresh;

/// Installs the ledger in an isolated world of the extension at `origin`, when known.
pub(in crate::driver::cdp) fn isolated_ledger(
    origin: Option<&str>,
    refresh: &PageRefresh,
) -> Result<String> {
    ledger::install(origin, World::Isolated, &refresh.swap.restored_globals)
}

/// Whether an evaluation of a ledger call reached a ledger.
pub(in crate::driver::cdp) fn is_kept(reply: Option<&Value>) -> bool {
    reply.is_some_and(|value| !value.is_null())
}

impl Session {
    /// Shuts down every copy running in an isolated context: from its ledger when it keeps one,
    /// else by scanning for it; `is_linked` tells whether its extension APIs still work and so hold
    /// listeners worth removing.
    pub(in crate::driver::cdp) async fn release_world(
        &mut self,
        context_id: u64,
        is_linked: bool,
    ) -> Result<()> {
        let released = self
            .value_in(&ledger::release(None, None)?, context_id)
            .await?;
        if is_kept(released.as_ref()) {
            return Ok(());
        }
        self.remove_isolated_listeners(context_id, is_linked).await
    }

    /// Shuts down every copy the ledger of the page's own context knows of.
    pub(in crate::driver::cdp) async fn release_page_world(
        &mut self,
        context_id: u64,
    ) -> Result<()> {
        self.value_in(&ledger::release(None, None)?, context_id)
            .await
            .map(|_released| ())
    }
}
