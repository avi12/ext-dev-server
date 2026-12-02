//! What the extension holds right now: its host access and the content scripts it registered at
//! runtime.

use std::sync::Arc;

use crate::driver::cdp::supervisor::relay;
use crate::driver::cdp::supervisor::Shared;
use crate::error::{Error, Result};
use crate::extension::content_scripts::{ContentScriptEntry, HostAccess};
use crate::extension::refresh::PageRefresh;

/// The extension's host access and the content scripts it registered at runtime, read together.
const EXTENSION_STATE: &str = r"Promise.all([
  chrome.permissions.getAll(),
  chrome.scripting?.getRegisteredContentScripts?.() ?? [],
])";

/// Merges `registered` into the loaded and the swapped build alike, and keeps it for the builds
/// still to come; returns the build that runs now. A build the client swapped in meanwhile is left
/// as the client merged it.
pub(super) fn merge_registered(
    shared: &Shared,
    registered: Vec<ContentScriptEntry>,
) -> Result<Arc<PageRefresh>> {
    let (loaded, swapped) = {
        let state = shared.state();
        (Arc::clone(&state.loaded), state.swapped.clone())
    };
    let merge = |refresh: &Arc<PageRefresh>| -> Result<Arc<PageRefresh>> {
        let is_unchanged = refresh.registered() == registered.as_slice();
        if is_unchanged {
            return Ok(Arc::clone(refresh));
        }
        Ok(Arc::new(refresh.with_registered(registered.clone())?))
    };
    let merged_loaded = merge(&loaded)?;
    let merged_swapped = swapped.as_ref().map(merge).transpose()?;
    let mut state = shared.state();
    state.registered = registered;
    if Arc::ptr_eq(&state.loaded, &loaded) {
        state.loaded = merged_loaded;
    }
    let is_swapped_current = match (&state.swapped, &swapped) {
        (Some(current), Some(read)) => Arc::ptr_eq(current, read),
        (current, read) => current.is_none() && read.is_none(),
    };
    if is_swapped_current {
        state.swapped = merged_swapped;
    }
    Ok(state
        .swapped
        .clone()
        .unwrap_or_else(|| Arc::clone(&state.loaded)))
}

/// The host access the extension holds and the content scripts it registered at runtime. Only a
/// service worker can be asked: an extension without one (no background at all, or a Manifest V2
/// background page, which this driver doesn't reach) is taken to hold what its content scripts
/// match.
pub(super) async fn extension_state(
    shared: &Shared,
) -> Result<(HostAccess, Vec<ContentScriptEntry>)> {
    let unasked = {
        let state = shared.state();
        let loaded = &state.loaded;
        loaded.background.is_none().then(|| HostAccess {
            origins: loaded.matches.clone(),
        })
    };
    if let Some(access) = unasked {
        return Ok((access, Vec::new()));
    }
    let read = relay::in_worker(shared, EXTENSION_STATE)
        .await?
        .map_err(Error::Protocol)?;
    Ok(serde_json::from_value(read)?)
}
