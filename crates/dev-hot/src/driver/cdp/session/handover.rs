//! Handing one frame a new copy of the scripts of both its worlds: the old copies are released
//! before or after the new ones run (the project's swap order), leftover elements are removed, and
//! the events the new copies wait for are fired again.

use serde_json::Value;

use crate::continuity::swap::SwapOrder;
use crate::driver::cdp::session::frames::FrameContexts;
use crate::driver::cdp::session::tracking::isolated_ledger;
use crate::driver::cdp::session::{Session, LINKED_CHECK, RELAY_RESET};
use crate::driver::ledger;
use crate::error::Result;
use crate::extension::content_scripts::{FrameUrl, World};
use crate::extension::refresh::{PageRefresh, Script};

/// What the frames of one target are handed, and the extension's origin when known.
#[derive(Clone, Copy)]
pub(in crate::driver::cdp) struct Handover<'refresh> {
    /// The build.
    pub(in crate::driver::cdp) refresh: &'refresh PageRefresh,
    /// `chrome-extension://<id>/`, which tells the extension's own calls apart in the page's world.
    pub(in crate::driver::cdp) origin: Option<&'refresh str>,
    /// Whether the target is a tab, whose root frame is its top frame, rather than a frame in
    /// another process.
    pub(in crate::driver::cdp) is_top_target: bool,
    /// Whether no run of the dev server serves the relayed worlds open now, as when it attaches:
    /// they are left out, and a frame whose isolated scripts have no world that reaches the
    /// extension is left to be relayed afresh rather than swapped and counted.
    pub(in crate::driver::cdp) is_relay_unserved: bool,
}

/// The copies one world of a frame is handed.
struct WorldCopies<'refresh> {
    context_id: u64,
    scripts: Vec<&'refresh Script>,
    /// Whether the world kept a ledger before this handover, so its old copies are known.
    is_ledger_kept: bool,
}

fn is_true(value: Option<&Value>) -> bool {
    value == Some(&Value::Bool(true))
}

impl Session {
    /// Hands one frame the scripts of both its worlds, unless its document already has them; a
    /// document that does gets the scripts that run again after a background swap. Tells whether
    /// anything was handed.
    pub(super) async fn swap_frame(
        &mut self,
        frame: &FrameContexts,
        frame_url: FrameUrl<'_>,
        handover: Handover<'_>,
    ) -> Result<bool> {
        let refresh = handover.refresh;
        let stale = self
            .value_in(&refresh.is_stale_expression(), frame.page)
            .await?;
        let is_stale = is_true(stale.as_ref());
        let is_untouched = !is_stale && refresh.rerun_files.is_empty();
        if is_untouched {
            return Ok(false);
        }
        // Only what this frame's entries run, besides the scripts the extension injects itself
        let in_frame = refresh.frame_scripts(frame_url, None);
        let is_isolated_checked = handover.is_relay_unserved && !in_frame.isolated.is_empty();
        if is_isolated_checked {
            let is_linked = match frame.isolated {
                Some(context_id) => {
                    is_true(self.value_in(LINKED_CHECK, context_id).await?.as_ref())
                }
                None => false,
            };
            if !is_linked {
                return Ok(false);
            }
        }
        let is_in_frame = |file: &str| {
            in_frame.page.contains(&file)
                || in_frame.isolated.contains(&file)
                || refresh
                    .injected_scripts
                    .iter()
                    .any(|script| script.file == file)
        };
        let is_chosen = |script: &&Script| {
            let is_wanted = is_stale || refresh.rerun_files.contains(&script.file);
            is_wanted && is_in_frame(&script.file) && !refresh.swap.is_reloaded_for(&script.file)
        };
        let page = self.page_copies(frame.page, handover, &is_chosen).await?;
        let isolated = self
            .isolated_copies(frame.isolated, refresh, &is_chosen)
            .await?;
        let is_anything_run = !page.scripts.is_empty()
            || isolated
                .as_ref()
                .is_some_and(|world| !world.scripts.is_empty());
        let is_idle = !is_stale && !is_anything_run;
        if is_idle {
            return Ok(false);
        }
        if is_stale {
            let styles = refresh.style_expression_for(&in_frame.style_sheets)?;
            self.value_in(&styles, frame.page).await?;
        }
        self.hand_over(&page, isolated.as_ref(), handover).await?;
        if is_stale {
            self.value_in(&refresh.mark_expression(), frame.page)
                .await?;
        }
        Ok(true)
    }

    /// The page's own world: its scripts, and those the extension injected into it itself, which
    /// its ledger tells.
    async fn page_copies<'refresh>(
        &mut self,
        context_id: u64,
        handover: Handover<'refresh>,
        is_chosen: &impl Fn(&&Script) -> bool,
    ) -> Result<WorldCopies<'refresh>> {
        let refresh = handover.refresh;
        let mut scripts: Vec<&Script> = refresh.page_scripts.iter().filter(is_chosen).collect();
        let swap = &refresh.swap;
        if !swap.is_ledger_kept() {
            return Ok(WorldCopies {
                context_id,
                scripts,
                is_ledger_kept: false,
            });
        }
        let install = ledger::install(handover.origin, World::Main, &swap.restored_globals)?;
        self.value_in(&install, context_id).await?;
        for script in refresh.injected_scripts.iter().filter(is_chosen) {
            let is_running = self
                .value_in(&ledger::has(&script.file)?, context_id)
                .await?;
            if is_true(is_running.as_ref()) {
                scripts.push(script);
            }
        }
        Ok(WorldCopies {
            context_id,
            scripts,
            is_ledger_kept: true,
        })
    }

    /// The extension's isolated world, when it has one that still reaches the extension: a reload
    /// cuts a tab's context off, where a new copy would only retire the one still serving the page
    /// and then fail.
    async fn isolated_copies<'refresh>(
        &mut self,
        context: Option<u64>,
        refresh: &'refresh PageRefresh,
        is_chosen: &impl Fn(&&Script) -> bool,
    ) -> Result<Option<WorldCopies<'refresh>>> {
        let scripts: Vec<&Script> = refresh.isolated_scripts.iter().filter(is_chosen).collect();
        let Some(context_id) = context.filter(|_| !scripts.is_empty()) else {
            return Ok(None);
        };
        let is_linked = self.value_in(LINKED_CHECK, context_id).await?;
        if !is_true(is_linked.as_ref()) {
            return Ok(None);
        }
        let presence = self.value_in(ledger::PRESENCE, context_id).await?;
        Ok(Some(WorldCopies {
            context_id,
            scripts,
            is_ledger_kept: is_true(presence.as_ref()),
        }))
    }

    async fn hand_over(
        &mut self,
        page: &WorldCopies<'_>,
        isolated: Option<&WorldCopies<'_>>,
        handover: Handover<'_>,
    ) -> Result<()> {
        let swap = &handover.refresh.swap;
        let is_new_first = swap.order == SwapOrder::NewFirst;
        if !is_new_first {
            self.release_old_copies(page, false).await?;
        }
        if let Some(world) = isolated {
            self.prepare_isolated(world, handover, is_new_first).await?;
        }
        if let Some(cleanup) = ledger::cleanup(&swap.cleanup_selectors)? {
            self.value_in(&cleanup, page.context_id).await?;
        }
        self.run_copies(page, false).await?;
        if let Some(world) = isolated {
            self.run_copies(world, true).await?;
        }
        if is_new_first {
            self.release_old_copies(page, true).await?;
            if let Some(world) = isolated {
                self.release_old_copies(world, true).await?;
            }
        }
        for world in std::iter::once(page).chain(isolated) {
            self.replay_events(world, handover.refresh).await?;
        }
        Ok(())
    }

    /// Readies an isolated world for new copies: one without a ledger has its old copies found by
    /// a scan, before the new ones run whatever the order, and then starts keeping one.
    async fn prepare_isolated(
        &mut self,
        world: &WorldCopies<'_>,
        handover: Handover<'_>,
        is_new_first: bool,
    ) -> Result<()> {
        if world.is_ledger_kept {
            if !is_new_first {
                self.release_old_copies(world, false).await?;
            }
            return Ok(());
        }
        self.release_world(world.context_id, true).await?;
        // A relayed world keeps its event listeners in its own `chrome`
        self.value_in(RELAY_RESET, world.context_id).await?;
        let install = isolated_ledger(handover.origin, handover.refresh)?;
        self.value_in(&install, world.context_id).await?;
        Ok(())
    }

    /// Releases the copies the world's ledger knows of each of its scripts, all of them or all but
    /// the new one.
    async fn release_old_copies(
        &mut self,
        world: &WorldCopies<'_>,
        is_new_kept: bool,
    ) -> Result<()> {
        if !world.is_ledger_kept {
            return Ok(());
        }
        for script in &world.scripts {
            let keep = is_new_kept.then_some(script.copy.as_str());
            let release = ledger::release(Some(&script.file), keep)?;
            self.value_in(&release, world.context_id).await?;
        }
        Ok(())
    }

    async fn run_copies(&mut self, world: &WorldCopies<'_>, is_isolated: bool) -> Result<()> {
        for script in &world.scripts {
            if is_isolated {
                self.value_in(&ledger::begin(&script.copy)?, world.context_id)
                    .await?;
            }
            self.value_in(&script.source, world.context_id).await?;
        }
        Ok(())
    }

    async fn replay_events(
        &mut self,
        world: &WorldCopies<'_>,
        refresh: &PageRefresh,
    ) -> Result<()> {
        for script in &world.scripts {
            for event in refresh.swap.replays_of(&script.file) {
                let replay = ledger::replay(&script.copy, event)?;
                self.value_in(&replay, world.context_id).await?;
            }
        }
        Ok(())
    }
}
