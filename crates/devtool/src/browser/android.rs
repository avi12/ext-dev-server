//! Firefox for Android on a device or emulator, over adb: opened on the start URL, its debugger
//! socket forwarded to a local port, and the extension installed as a temporary add-on from a
//! device folder kept in line with the build. From there it is the same RDP target as desktop
//! Firefox. The app and its profile are the user's: nothing is cloned, the session's prefs are put
//! back when it ends, and Firefox keeps running.

mod adb;
mod mirror;
mod ownership;
mod tar;

use dev_hot::backoff::Backoff;
use std::future::Future;
use std::sync::Arc;

use dev_hot::driver::rdp::{PrefValue, RdpClient};
use dev_hot::driver::BrowserDriver;
use dev_hot::extension::content_scripts::ContentScriptEntry;
use dev_hot::extension::pages::hot::ServedScripts;
use dev_hot::extension::pages::PagePlan;
use dev_hot::extension::refresh::PageRefresh;
use dev_hot::types::Port;
use serde_json::Value;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use self::adb::Adb;
use self::mirror::DeviceMirror;
use crate::browser::firefox::gecko_id;
use crate::browser::startup::{CONNECT_RETRY_DELAY, STARTUP_TIMEOUT};
use crate::browser::Launch;
use crate::error::{Error, Result};
use crate::launcher::log_event;
use crate::profile::firefox::{GRANT_HOST_ACCESS_PREF, MUTED_VOLUME_SCALE, VOLUME_SCALE_PREF};

const DEBUGGING_OFF_HINT: &str =
    "Firefox on the device does not answer: turn on Settings > Remote debugging via USB";

/// The prefs a session sets in the app's own profile, and puts back when it ends.
fn session_prefs() -> [(&'static str, PrefValue); 2] {
    [
        (
            VOLUME_SCALE_PREF,
            PrefValue::Char(MUTED_VOLUME_SCALE.to_owned()),
        ),
        (GRANT_HOST_ACCESS_PREF, PrefValue::Bool(true)),
    ]
}

/// Firefox for Android as the rebuild loop drives it: desktop Firefox's RDP client, except that
/// each install goes through the device folder.
#[derive(Debug, Clone)]
pub(crate) struct AndroidDriver {
    client: RdpClient,
    mirror: Arc<DeviceMirror>,
}

impl AndroidDriver {
    /// Only a device failure is reported as one: Firefox's own errors keep their wording.
    async fn install(&self) -> dev_hot::Result<()> {
        let staged = self.mirror.stage_install().await;
        let folder = staged.map_err(|error| host_error(&error))?;
        self.client.install_temporary_addon(&folder).await?;
        let recorded = self.mirror.installed(folder).await;
        recorded.map_err(|error| host_error(&error))
    }
}

/// A device failure as the rebuild loop reports it.
fn host_error(error: &Error) -> dev_hot::Error {
    dev_hot::Error::Host {
        message: error.to_string(),
    }
}

// A method left to the trait's default would silently drop what the client does
#[deny(clippy::missing_trait_methods)]
impl BrowserDriver for AndroidDriver {
    fn is_extension_reachable(&self) -> bool {
        self.client.is_extension_reachable()
    }

    fn is_load_intercepted(&self) -> bool {
        self.client.is_load_intercepted()
    }

    fn is_reload_restarting_scripts(&self) -> bool {
        self.client.is_reload_restarting_scripts()
    }

    fn intercept_loads(&self, swapped: Option<Arc<PageRefresh>>) {
        self.client.intercept_loads(swapped);
    }

    fn swap_background(
        &self,
        refresh: &PageRefresh,
    ) -> impl Future<Output = dev_hot::Result<bool>> + Send {
        self.client.swap_background(refresh)
    }

    fn is_busy(&self, probe: &str) -> impl Future<Output = dev_hot::Result<bool>> + Send {
        self.client.is_busy(probe)
    }

    fn built_in_job_check(&self) -> Option<&'static str> {
        self.client.built_in_job_check()
    }

    fn offscreen_documents(&self) -> impl Future<Output = dev_hot::Result<Vec<String>>> + Send {
        self.client.offscreen_documents()
    }

    fn set_page_prelude(&self, prelude: &str) {
        self.client.set_page_prelude(prelude);
    }

    fn release(&self) -> impl Future<Output = usize> + Send {
        self.client.release()
    }

    fn user_script_files(&self) -> impl Future<Output = dev_hot::Result<Vec<String>>> + Send {
        self.client.user_script_files()
    }

    fn redraw_icon(&self) -> impl Future<Output = dev_hot::Result<bool>> + Send {
        self.client.redraw_icon()
    }

    async fn publish_build(&self) -> dev_hot::Result<()> {
        self.client.publish_build().await?;
        let published = self.mirror.update_installed().await;
        published.map_err(|error| host_error(&error))
    }

    async fn apply_manifest(&self, loaded: &Value, built: &PageRefresh) -> dev_hot::Result<bool> {
        // The device's copy is the one the add-on reads
        self.publish_build().await?;
        self.client.apply_manifest(loaded, built).await
    }

    fn swap_ran_files(
        &self,
        refresh: &PageRefresh,
        changed: &[String],
    ) -> impl Future<Output = dev_hot::Result<usize>> + Send {
        self.client.swap_ran_files(refresh, changed)
    }

    fn forget_cached_files(
        &self,
        refresh: &PageRefresh,
    ) -> impl Future<Output = dev_hot::Result<()>> + Send {
        self.client.forget_cached_files(refresh)
    }

    async fn reload_extension(&self, loaded: &PageRefresh) -> dev_hot::Result<usize> {
        // The install copies the build, so the hot bundles go into it first
        self.client.publish_build().await?;
        self.client.reinstall(loaded, self.install()).await
    }

    /// Never reached: Firefox for Android applies no extension theme, so a theme is refused
    /// before it launches (`Browser::theme_support`); installing again is the nearest there is.
    async fn repaint_theme(&self, theme: &PageRefresh) -> dev_hot::Result<()> {
        self.reload_extension(theme).await.map(|_pages| ())
    }

    fn refresh_pages(
        &self,
        refresh: &PageRefresh,
    ) -> impl Future<Output = dev_hot::Result<usize>> + Send {
        self.client.refresh_pages(refresh)
    }

    fn is_reloadable_in_place(&self) -> bool {
        self.client.is_reloadable_in_place()
    }

    fn reload_rulesets(
        &self,
        changed: &[String],
    ) -> impl Future<Output = dev_hot::Result<()>> + Send {
        self.client.reload_rulesets(changed)
    }

    fn write_messages(
        &self,
        refresh: &PageRefresh,
    ) -> impl Future<Output = dev_hot::Result<()>> + Send {
        self.client.write_messages(refresh)
    }

    fn serve_hot_scripts(&self, scripts: ServedScripts) -> bool {
        self.client.serve_hot_scripts(scripts)
    }

    fn refresh_extension_pages(
        &self,
        plan: &PagePlan,
    ) -> impl Future<Output = dev_hot::Result<usize>> + Send {
        self.client.refresh_extension_pages(plan)
    }

    fn evaluate_in_background(
        &self,
        expression: &str,
    ) -> impl Future<Output = dev_hot::Result<Option<Value>>> + Send {
        self.client.evaluate_in_background(expression)
    }

    fn registered_content_scripts(
        &self,
    ) -> impl Future<Output = dev_hot::Result<Vec<ContentScriptEntry>>> + Send {
        self.client.registered_content_scripts()
    }
}

/// The device side of a running session.
#[derive(Debug)]
pub(crate) struct DeviceSession {
    adb: Adb,
    client: RdpClient,
    port: u16,
    /// Each session pref with the value it held before.
    replaced: Vec<(&'static str, Option<PrefValue>)>,
}

impl DeviceSession {
    /// Resolves once Firefox closes, stops debugging or the device goes away.
    pub(crate) async fn wait_closed(&self) {
        self.client.wait_closed().await.ok();
    }

    /// Puts the session prefs back and drops the port forward; Firefox keeps running.
    pub(crate) async fn release(self) {
        for (name, previous) in &self.replaced {
            if let Err(error) = self.client.restore_pref(name, previous.as_ref()).await {
                log_event(&format!("Could not put {name} back on the device: {error}"));
            }
        }
        self.adb.remove_forward(self.port).await;
        // Last, so the push a stop cut short has let go of the file by now
        self.adb.remove_local_archive().await;
    }
}

/// What a stop puts back. A pref already holding the session's value is what a session that never
/// got to stop left behind (the device was unplugged, Firefox was killed), so it is cleared:
/// restoring it would keep the app muted for good.
fn previous_to_restore(previous: Option<PrefValue>, session: &PrefValue) -> Option<PrefValue> {
    previous.filter(|held| held != session)
}

/// Sets the session prefs, once the debugger answers: Firefox opens it some time after it starts.
/// The first one waits for the debugger, the rest then go at once. Each one set is recorded in
/// `replaced`, so a start cut short puts it back.
async fn replace_prefs_when_ready(
    client: &RdpClient,
    replaced: &mut Vec<(&'static str, Option<PrefValue>)>,
) -> Result<()> {
    let [(first_name, first_value), rest @ ..] = session_prefs();
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let mut backoff = Backoff::new(CONNECT_RETRY_DELAY);
    let previous = loop {
        match client.replace_pref(first_name, &first_value).await {
            Ok(previous) => break previous,
            Err(_) if Instant::now() < deadline => backoff.wait().await,
            Err(error) => return Err(Error::Device(format!("{DEBUGGING_OFF_HINT} ({error})"))),
        }
    };
    replaced.push((first_name, previous_to_restore(previous, &first_value)));
    let mut pending = tokio::task::JoinSet::new();
    for (name, value) in rest {
        let client = client.clone();
        pending.spawn(async move {
            let previous = client.replace_pref(name, &value).await;
            (
                name,
                previous.map(|previous| previous_to_restore(previous, &value)),
            )
        });
    }
    let mut failure = None;
    while let Some(joined) = pending.join_next().await {
        match joined {
            Ok((name, Ok(previous))) => replaced.push((name, previous)),
            Ok((_, Err(error))) => {
                failure = Some(Error::Device(format!("{DEBUGGING_OFF_HINT} ({error})")));
            }
            Err(error) => failure = Some(std::io::Error::other(error).into()),
        }
    }
    failure.map_or(Ok(()), Err)
}

/// Opens Firefox on the device `serial` names, or the only one connected, mutes it and installs
/// the extension from a device folder. `None` when `interrupted` cuts the start short, after
/// what it had changed on the device is put back.
pub(crate) async fn launch(
    launch: Launch<'_>,
    serial: Option<&str>,
    interrupted: &CancellationToken,
) -> Result<Option<(DeviceSession, AndroidDriver)>> {
    let Launch {
        project,
        extension_directory,
        environment,
        loaded,
        ..
    } = launch;
    let package = project.android.package.as_str();
    let adb = Adb::connect(environment, serial).await?;
    log_event(&format!("Opening {package} on {}", adb.serial()));
    // A forward does not need the app's socket yet, so both go at once
    let ((), port) = tokio::try_join!(
        adb.open_url(package, project.android_start_url()),
        adb.forward_debugger(package)
    )?;
    let client = RdpClient::new(Port::new(port)?, extension_directory.to_path_buf())
        .resuming(project.resume.settings());
    let mut session = DeviceSession {
        adb: adb.clone(),
        client: client.clone(),
        port,
        replaced: Vec::new(),
    };
    let starting = async {
        let gecko_id = gecko_id(extension_directory)?;
        // Emptying the device folder needs no debugger, so it runs while the prefs wait for one
        let ((), mirror) = tokio::try_join!(
            replace_prefs_when_ready(&client, &mut session.replaced),
            DeviceMirror::create(adb, extension_directory.to_path_buf(), &gecko_id)
        )?;
        install_first(mirror, client.clone(), loaded).await
    };
    let started = interrupted.run_until_cancelled(starting).await;
    match started {
        Some(Ok(driver)) => Ok(Some((session, driver))),
        Some(Err(error)) => {
            session.release().await;
            Err(error)
        }
        None => {
            log_event("Interrupted");
            session.release().await;
            Ok(None)
        }
    }
}

/// Installs the extension from the fresh device folder `mirror`.
async fn install_first(
    mirror: DeviceMirror,
    client: RdpClient,
    loaded: &PageRefresh,
) -> Result<AndroidDriver> {
    let driver = AndroidDriver {
        client,
        mirror: Arc::new(mirror),
    };
    driver.reload_extension(loaded).await?;
    Ok(driver)
}

#[cfg(test)]
mod tests {
    use crate::browser::android::*;

    #[test]
    fn a_left_over_session_value_is_cleared_instead_of_restored() {
        let muted = PrefValue::Char(MUTED_VOLUME_SCALE.to_owned());
        let loud = PrefValue::Char("1.0".to_owned());
        assert_eq!(previous_to_restore(Some(muted.clone()), &muted), None);
        assert_eq!(previous_to_restore(None, &muted), None);
        assert_eq!(previous_to_restore(Some(loud.clone()), &muted), Some(loud));
    }
}
