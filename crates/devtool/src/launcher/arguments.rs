//! `devtool dev`'s command line.

use std::path::PathBuf;

use clap::Args;

use crate::browser::Browser;

/// `devtool dev`'s arguments.
#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one independent command-line switch"
)]
pub struct DevArgs {
    /// Develop in Edge instead of Chrome.
    #[arg(long = "edge", conflicts_with_all = ["is_opera", "is_firefox", "is_android"])]
    is_edge: bool,
    /// Develop in Opera instead of Chrome.
    #[arg(long = "opera", conflicts_with_all = ["is_firefox", "is_android"])]
    is_opera: bool,
    /// Develop in Firefox instead of Chrome.
    #[arg(long = "firefox", conflicts_with = "is_android")]
    is_firefox: bool,
    /// Launch Firefox without automation flags, to sign in to Google.
    #[arg(long = "no-marionette", requires = "is_firefox")]
    pub(super) is_marionette_disabled: bool,
    /// Develop in Firefox for Android on a device or emulator, over adb.
    #[arg(long = "android")]
    is_android: bool,
    /// The device to use when several are connected, as `adb devices` lists it.
    #[arg(long, requires = "is_android")]
    pub(super) android_serial: Option<String>,
    /// The extension project, or the monorepo holding it.
    #[arg(long, default_value = ".")]
    pub(super) project_root: PathBuf,
    /// Opens this page instead of the configured `start-url`, for this run only.
    #[arg(long)]
    pub(super) start_url: Option<String>,
    /// In a monorepo, the workspace package to develop, by its folder's name (`--package dark`
    /// for `packages/dark`).
    #[arg(long)]
    pub(super) package: Option<String>,
    /// On Windows, run on a private desktop: the browser is headed, yet none of its windows can
    /// show or take the foreground.
    #[arg(long = "hidden-desktop", conflicts_with = "is_android")]
    pub(super) is_desktop_hidden: bool,
    /// Opens no browser: hot swaps into the one you already use, with the build loaded unpacked
    /// there (Firefox: installed as a temporary add-on).
    #[arg(
        long = "attach",
        conflicts_with_all = ["is_android", "is_desktop_hidden", "is_marionette_disabled", "start_url"]
    )]
    pub(super) is_attached: bool,
    /// Builds nothing: sideloads this extension folder or zip, and swaps in its changes.
    #[arg(long, value_name = "PATH", conflicts_with = "package")]
    pub(super) extension: Option<PathBuf>,
}

impl DevArgs {
    pub(super) const fn browser(&self) -> Browser {
        if self.is_android {
            return Browser::FirefoxAndroid;
        }
        if self.is_firefox {
            return Browser::Firefox;
        }
        if self.is_opera {
            return Browser::Opera;
        }
        if self.is_edge {
            return Browser::Edge;
        }
        Browser::Chrome
    }
}
