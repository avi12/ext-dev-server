//! The add-on's background: woken if its event page sleeps, and ended and started again to run a
//! rebuild of what it runs, which Firefox reads anew from disk. Only the document is replaced, so
//! storage, alarms, registrations, open pages and content scripts stay as they are.

use std::future::Future;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::time::sleep;

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::documents::addon::evaluate_in_addon;
use crate::driver::rdp::lifecycle::menus;
use crate::driver::rdp::lifecycle::reinstall::or_warn;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::RdpClient;
use crate::error::{Error, Result};
use crate::extension::refresh::PageRefresh;

/// Starts the temporary add-on's event page unless it runs; `false` for an add-on without a
/// background.
const WAKE_EXPRESSION: &str = r"(async () => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension?.manifest.background) return false;
  await extension.wakeupBackground?.();
  return true;
})()";
/// Ends the temporary add-on's background, even with a debugger attached or a listener still
/// running, and answers its state then.
const END_EXPRESSION: &str = r#"(async () => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension) return null;
  if (extension.backgroundState !== "stopped") {
    await extension.terminateBackground({ ignoreDevToolsAttached: true, disableResetIdleForTest: true });
  }
  return extension.backgroundState;
})()"#;
/// Fires the `runtime.onInstalled` ("update") a reload would have fired, which Firefox ties to the
/// add-on's first background start.
const FIRE_INSTALLED_EXPRESSION: &str = r#"(() => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension) return false;
  const { startupReason, addonData } = extension;
  const { oldVersion } = addonData;
  extension.startupReason = "ADDON_UPGRADE";
  addonData.oldVersion = extension.version;
  extension.emit("background-first-run");
  extension.startupReason = startupReason;
  addonData.oldVersion = oldVersion;
  return true;
})()"#;
/// Takes out the menus the ending background made, which a persistent one's outlive it.
const REMOVE_MENUS_EXPRESSION: &str = "(browser.menus ?? browser.contextMenus)?.removeAll()";
/// How many times a background whose suspension was called off is ended again.
const END_ATTEMPTS: u32 = 5;

/// Where an add-on's background is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum BackgroundState {
    Starting,
    Running,
    Suspending,
    Stopped,
}

/// Ends the background and waits for it to be gone.
async fn end(connection: &Connection) -> Result<()> {
    for _ in 0..END_ATTEMPTS {
        let state = value_in_parent(connection, END_EXPRESSION).await?;
        let state: Option<BackgroundState> = serde_json::from_value(state)?;
        let is_stopped = state == Some(BackgroundState::Stopped);
        if is_stopped {
            return Ok(());
        }
        sleep(BACKGROUND_DELAY).await;
    }
    Err(Error::Protocol(
        "the add-on's background would not end".to_owned(),
    ))
}

/// How often, and how many times, a woken add-on is asked for its background.
const BACKGROUND_DELAY: Duration = Duration::from_millis(100);
const BACKGROUND_ATTEMPTS: u32 = 50;

impl RdpClient {
    /// Ends the background of `loaded` and starts it on the build on disk, handing it what a
    /// reload would have: its menus made anew, its running jobs and, unless the project turns it
    /// off, `onInstalled`. `false` for an add-on without a background.
    pub(in crate::driver::rdp) async fn restart_background(
        &self,
        loaded: &PageRefresh,
    ) -> Result<bool> {
        self.restart_background_around(loaded, async { Ok(()) })
            .await
    }

    /// [`Self::restart_background`] with `change` made to the add-on while no background runs, for
    /// what the old one must not see and the new one starts with.
    pub(in crate::driver::rdp) async fn restart_background_around(
        &self,
        loaded: &PageRefresh,
        change: impl Future<Output = Result<()>> + Send,
    ) -> Result<bool> {
        let connection = Connection::open(self.port).await?;
        let jobs = or_warn(
            self.save_jobs(&connection).await,
            "resume: the running jobs could not be read",
        );
        let cleared = or_warn(
            menus::clear(&connection).await,
            "the stale menus were not cleared",
        );
        // A sleeping event page is woken too: only its own API takes the old menus out
        if self
            .evaluate_woken(REMOVE_MENUS_EXPRESSION)
            .await?
            .is_none()
        {
            return Ok(false);
        }
        if let Err(error) = end(&connection).await {
            self.restore_menus(cleared).await?;
            return Err(error);
        }
        or_warn(
            menus::forget_fallback(&connection).await,
            "the menus may not be made anew",
        );
        let changed = change.await;
        self.evaluate_woken("true").await?;
        if !loaded.swap.is_installed_event_skipped {
            value_in_parent(&connection, FIRE_INSTALLED_EXPRESSION).await?;
        }
        or_warn(
            self.restore_menus(cleared).await,
            "the menus were not given back",
        );
        if let Some(jobs) = jobs {
            or_warn(
                self.restore_jobs(&jobs).await,
                "resume: the jobs were not started again",
            );
        }
        // After the background is back either way, so a change that failed leaves one running
        changed?;
        Ok(true)
    }

    /// The value of `expression` in the add-on's background, waking it first; `None` for an
    /// add-on without one.
    pub(in crate::driver::rdp) async fn evaluate_woken(
        &self,
        expression: &str,
    ) -> Result<Option<Value>> {
        for _ in 0..BACKGROUND_ATTEMPTS {
            let connection = Connection::open(self.port).await?;
            let is_woken = value_in_parent(&connection, WAKE_EXPRESSION).await?;
            let has_background = is_woken == Value::Bool(true);
            if !has_background {
                return Ok(None);
            }
            if let Some(value) = evaluate_in_addon(&connection, expression).await? {
                return Ok(Some(value));
            }
            sleep(BACKGROUND_DELAY).await;
        }
        Err(Error::Protocol(
            "the add-on's background never came up".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::rdp::lifecycle::background::*;

    #[test]
    fn an_add_on_without_a_background_has_no_state() -> Result<()> {
        let states: [Option<BackgroundState>; 2] =
            serde_json::from_value(json!(["stopped", null]))?;
        assert_eq!(states, [Some(BackgroundState::Stopped), None]);
        Ok(())
    }
}
