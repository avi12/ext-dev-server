//! What the extension holds right now: its host access, the content scripts it registered at
//! runtime, and the locale the browser chose for it.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::timeout;

use crate::driver::cdp::supervisor::relay;
use crate::driver::cdp::supervisor::Shared;
use crate::error::{Error, Result};
use crate::extension::content_scripts::{ContentScriptEntry, HostAccess};
use crate::extension::manifest_change::own_registration_prefix;
use crate::extension::refresh::PageRefresh;

/// The extension's host access, the content scripts it registered at runtime and its locale, read
/// together.
const EXTENSION_STATE: &str = concat!(
    r"Promise.all([
  chrome.permissions.getAll(),
  Promise.resolve(chrome.scripting?.getRegisteredContentScripts?.() ?? [])
    .then(scripts => scripts.filter(script => !script.id.startsWith('",
    own_registration_prefix!(),
    r"'))),
  chrome.runtime.getManifest().current_locale ?? null,
])"
);

/// How long the background may take to tell what the extension holds.
const STATE_TIMEOUT: Duration = Duration::from_secs(8);

/// What the extension holds right now.
#[derive(Debug, Default)]
pub(super) struct ExtensionState {
    pub(super) access: HostAccess,
    pub(super) registered: Vec<ContentScriptEntry>,
    /// The locale the browser chose for the extension, when it told.
    pub(super) locale: Option<String>,
}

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

/// What the extension is taken to hold when its background can't tell: what its content scripts
/// match, the content scripts it registered as last read, and its default locale.
fn assumed_state(shared: &Shared) -> ExtensionState {
    let state = shared.state();
    ExtensionState {
        access: HostAccess {
            origins: state.loaded.matches.clone(),
        },
        registered: state.registered.clone(),
        locale: None,
    }
}

async fn read_state(shared: &Shared) -> Result<ExtensionState> {
    let read = relay::in_worker(shared, EXTENSION_STATE)
        .await?
        .map_err(Error::Protocol)?;
    let (access, registered, locale) = serde_json::from_value(read)?;
    Ok(ExtensionState {
        access,
        registered,
        locale,
    })
}

/// What the extension holds right now. Only a service worker can be asked: an extension without
/// one (no background at all, or a Manifest V2 background page, which this driver doesn't reach),
/// or a background that doesn't answer within [`STATE_TIMEOUT`], is taken to hold what
/// [`assumed_state`] says, so the open frames are brought in line all the same.
pub(super) async fn extension_state(shared: &Shared) -> ExtensionState {
    let has_background = shared.state().loaded.background.is_some();
    if !has_background {
        return assumed_state(shared);
    }
    let failure = match timeout(STATE_TIMEOUT, read_state(shared)).await {
        Ok(Ok(state)) => return state,
        Ok(Err(error)) => error.to_string(),
        Err(_elapsed) => format!("no answer within {}s", STATE_TIMEOUT.as_secs()),
    };
    tracing::warn!(
        "the background did not tell what the extension holds ({failure}) - taking the host access its manifest asks for"
    );
    assumed_state(shared)
}
