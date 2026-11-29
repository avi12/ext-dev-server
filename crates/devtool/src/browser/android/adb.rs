//! The adb commands the Android target needs, all on one device: starting Firefox there, forwarding
//! its debugger socket, and writing files into a folder Firefox can read.

use std::ffi::OsStr;
use std::path::PathBuf;

use crate::error::{Error, Result};
use crate::process::Invocation;
use crate::profile::Environment;

/// The state `adb devices` lists a usable device in.
const READY_STATE: &str = "device";
/// Firefox for Android's debugger listens on this abstract socket, named after the app.
const DEBUGGER_SOCKET_NAME: &str = "firefox-debugger-socket";
const VIEW_ACTION: &str = "android.intent.action.VIEW";
/// The app only takes web addresses as a link to open; anything else just starts it.
const WEB_SCHEMES: [&str; 2] = ["https://", "http://"];
/// Asks the forward for any free local port.
const ANY_LOCAL_PORT: &str = "tcp:0";
const SDK_ROOT_VARIABLES: [&str; 2] = ["ANDROID_HOME", "ANDROID_SDK_ROOT"];
const PATH_VARIABLE: &str = "PATH";
const PLATFORM_TOOLS_DIRECTORY: &str = "platform-tools";
const WINDOWS_ADB: &str = "adb.exe";
const UNIX_ADB: &str = "adb";
/// Where Android Studio puts the SDK unless told otherwise.
const WINDOWS_DEFAULT_SDK: &str = "Android/Sdk";
const MAC_DEFAULT_SDK: &str = "Library/Android/sdk";
const LINUX_DEFAULT_SDK: &str = "Android/Sdk";

/// adb bound to one device.
#[derive(Debug, Clone)]
pub(super) struct Adb {
    binary: PathBuf,
    serial: String,
}

/// The serials `adb devices` lists as ready.
fn parse_ready_devices(listing: &str) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(_, state)| state.trim() == READY_STATE)
        .map(|(serial, _)| serial.trim().to_owned())
        .collect()
}

/// The requested device when it is connected, else the only one connected.
fn pick_device(ready: Vec<String>, requested: Option<&str>) -> Result<String> {
    if let Some(serial) = requested {
        return ready
            .into_iter()
            .find(|candidate| candidate == serial)
            .ok_or_else(|| Error::Device(format!("no device {serial} is connected")));
    }
    match <[String; 1]>::try_from(ready) {
        Ok([serial]) => Ok(serial),
        Err(ready) if ready.is_empty() => Err(Error::Device(
            "no Android device or emulator is connected".to_owned(),
        )),
        Err(ready) => Err(Error::Device(format!(
            "several devices are connected ({}); pass --android-serial",
            ready.join(", ")
        ))),
    }
}

/// A path or address quoted for the device's shell.
pub(super) fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The shell command that opens `url` in the app, starting it when it isn't running.
fn start_command(package: &str, url: &str) -> String {
    let is_web_address = WEB_SCHEMES.iter().any(|scheme| url.starts_with(scheme));
    if !is_web_address {
        return format!(
            "monkey -p {} -c android.intent.category.LAUNCHER 1",
            quoted(package)
        );
    }
    format!(
        "am start -a {VIEW_ACTION} -d {} -p {}",
        quoted(url),
        quoted(package)
    )
}

fn default_sdk(environment: &Environment) -> PathBuf {
    if cfg!(windows) {
        return environment
            .directory("LOCALAPPDATA")
            .join(WINDOWS_DEFAULT_SDK);
    }
    if cfg!(target_os = "macos") {
        return environment.home().join(MAC_DEFAULT_SDK);
    }
    environment.home().join(LINUX_DEFAULT_SDK)
}

/// adb on `PATH`, else in the SDK `ANDROID_HOME` or `ANDROID_SDK_ROOT` names, else in Android
/// Studio's default SDK.
fn find_adb(environment: &Environment) -> Result<PathBuf> {
    let name = if cfg!(windows) { WINDOWS_ADB } else { UNIX_ADB };
    let on_path = environment
        .get(PATH_VARIABLE)
        .map_or_else(Vec::new, |paths| std::env::split_paths(paths).collect());
    let sdk_tools = SDK_ROOT_VARIABLES
        .iter()
        .filter_map(|variable| environment.get(variable))
        .map(PathBuf::from)
        .chain([default_sdk(environment)])
        .map(|root| root.join(PLATFORM_TOOLS_DIRECTORY));
    on_path
        .into_iter()
        .chain(sdk_tools)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            Error::Device("could not find adb: put it on PATH or set ANDROID_HOME".to_owned())
        })
}

impl Adb {
    /// The device `requested` names, or the only one connected.
    pub(super) async fn connect(
        environment: &Environment,
        requested: Option<&str>,
    ) -> Result<Self> {
        let binary = find_adb(environment)?;
        let listing = Invocation::new(&binary)
            .args(["devices"])
            .capture_checked()
            .await?;
        let serial = pick_device(parse_ready_devices(&listing), requested)?;
        Ok(Self { binary, serial })
    }

    pub(super) fn serial(&self) -> &str {
        &self.serial
    }

    fn invocation<I, S>(&self, args: I) -> Invocation
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Invocation::new(&self.binary)
            .args(["-s", self.serial.as_str()])
            .args(args)
    }

    /// Runs `command` in the device's shell.
    pub(super) async fn shell(&self, command: &str) -> Result<String> {
        Ok(self
            .invocation(["shell", command])
            .capture_checked()
            .await?)
    }

    /// Opens `url` in the app, starting it when it isn't running.
    pub(super) async fn open_url(&self, package: &str, url: &str) -> Result<()> {
        self.shell(&start_command(package, url)).await?;
        Ok(())
    }

    /// A free local port forwarded to the app's debugger socket.
    pub(super) async fn forward_debugger(&self, package: &str) -> Result<u16> {
        let remote = format!("localabstract:{package}/{DEBUGGER_SOCKET_NAME}");
        let port = self
            .invocation(["forward", ANY_LOCAL_PORT, remote.as_str()])
            .capture_checked()
            .await?;
        port.trim()
            .parse()
            .map_err(|_| Error::Device(format!("adb forwarded to an unreadable port {port}")))
    }

    /// Drops the forward; best effort, since the device may be gone.
    pub(super) async fn remove_forward(&self, port: u16) {
        let local = format!("tcp:{port}");
        self.invocation(["forward", "--remove", local.as_str()])
            .capture_all()
            .await
            .ok();
    }

    /// Where an archive waits on this computer while it is pushed.
    fn local_archive(&self) -> PathBuf {
        let device_name = self
            .serial
            .replace(|character: char| !character.is_ascii_alphanumeric(), "-");
        std::env::temp_dir().join(format!(
            "devtool-android-{}-{device_name}.tar",
            std::process::id()
        ))
    }

    /// Deletes the archive a push cut short by a stop left on this computer, if any.
    pub(super) async fn remove_local_archive(&self) {
        tokio::fs::remove_file(self.local_archive()).await.ok();
    }

    /// Unpacks a tar archive into `folder` on the device, creating it first. The archive travels
    /// as a file: adb forwards a large stdin unreliably, so piping it would cut it short.
    pub(super) async fn extract(&self, folder: &str, archive: &[u8]) -> Result<()> {
        let local = self.local_archive();
        tokio::fs::write(&local, archive).await?;
        let device_archive = format!("{folder}.tar");
        let pushed = self
            .invocation([
                OsStr::new("push"),
                local.as_os_str(),
                OsStr::new(&device_archive),
            ])
            .capture_checked()
            .await;
        tokio::fs::remove_file(&local).await.ok();
        pushed?;
        let command = format!(
            "mkdir -p {folder} && tar -xf {archive} -C {folder} && rm -f {archive}",
            folder = quoted(folder),
            archive = quoted(&device_archive)
        );
        self.shell(&command).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::browser::android::adb::*;

    const LISTING: &str = "List of devices attached\nemulator-5554\tdevice\nR5CT\tunauthorized\n\n";

    #[test]
    fn only_ready_devices_are_listed() {
        assert_eq!(parse_ready_devices(LISTING), ["emulator-5554"]);
        assert_eq!(
            parse_ready_devices("List of devices attached\n\n"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_only_device_is_picked_and_a_choice_is_required_among_several() -> Result<()> {
        let one = vec!["a".to_owned()];
        assert_eq!(pick_device(one.clone(), None)?, "a");
        assert!(pick_device(one, Some("b")).is_err());
        assert!(pick_device(Vec::new(), None).is_err());
        let two = vec!["a".to_owned(), "b".to_owned()];
        assert!(pick_device(two.clone(), None).is_err());
        assert_eq!(pick_device(two, Some("b"))?, "b");
        Ok(())
    }

    #[test]
    fn shell_paths_are_single_quoted() {
        assert_eq!(quoted("/a b/it's"), r"'/a b/it'\''s'");
    }

    #[test]
    fn a_web_address_is_opened_and_anything_else_starts_the_app() {
        assert_eq!(
            start_command("org.mozilla.fenix", "https://a.test/?x=1&y"),
            "am start -a android.intent.action.VIEW -d 'https://a.test/?x=1&y' -p 'org.mozilla.fenix'"
        );
        assert_eq!(
            start_command("org.mozilla.fenix", "about:blank"),
            "monkey -p 'org.mozilla.fenix' -c android.intent.category.LAUNCHER 1"
        );
    }
}
