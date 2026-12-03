//! A frame's worlds, sorted by whether they serve the extension.

use crate::driver::cdp::session::frames::FrameWorlds;
use crate::driver::cdp::supervisor::{Relay, Shared};

/// One frame's worlds, sorted by what serves it.
pub(super) struct Worlds<'frame> {
    pub(super) frame: &'frame FrameWorlds,
    pub(super) page: u64,
    /// Isolated worlds that reach the extension and run its scripts.
    pub(super) live: Vec<u64>,
    /// Isolated worlds that reach the extension, whose scripts the dev server stopped.
    pub(super) stopped_linked: Vec<u64>,
    /// Isolated worlds a reload cut off, not yet shut down, and relayed worlds of an earlier run
    /// of the dev server, whose binding no longer reaches it.
    pub(super) cut_off: Vec<u64>,
    pub(super) relay: Option<Relay>,
    pub(super) is_page_stopped: bool,
}

pub(super) fn sort_worlds<'frame>(
    shared: &Shared,
    session: &str,
    worlds: &'frame FrameWorlds,
    page: u64,
) -> Worlds<'frame> {
    let state = shared.state();
    let relay = state
        .relays
        .iter()
        .find(|relay| relay.session == session && relay.frame_id == worlds.frame_id)
        .cloned();
    let is_stopped = |context_id: u64| state.stopped.contains(&(session.to_owned(), context_id));
    let mut sorted = Worlds {
        frame: worlds,
        page,
        live: Vec::new(),
        stopped_linked: Vec::new(),
        cut_off: Vec::new(),
        is_page_stopped: is_stopped(page),
        relay: None,
    };
    for &(context_id, is_linked) in &worlds.extension {
        let is_relay = relay
            .as_ref()
            .is_some_and(|relay| relay.context_id == context_id);
        let is_unserved_relay = !is_relay && worlds.relayed.contains(&context_id);
        let is_linked = is_linked && !is_unserved_relay;
        match (is_relay, is_linked, is_stopped(context_id)) {
            (true, _, false) => sorted.relay.clone_from(&relay),
            (false, false, true) => {}
            (false, true, false) => sorted.live.push(context_id),
            (_, true, true) | (true, false, true) => sorted.stopped_linked.push(context_id),
            (false, false, false) => sorted.cut_off.push(context_id),
        }
    }
    sorted
}
