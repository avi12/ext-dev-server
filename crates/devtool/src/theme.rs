//! Live repaint of a theme (a manifest `theme` key and no code) in Chromium. Each rebuild is
//! checked, loaded into the running browser and confirmed painted; a browser that doesn't repaint
//! is relaunched on the new theme. On Windows the repaint library, loaded into the browser the
//! server launched, also has the browser's own theme-change handling repaint every frame.

mod browser;
mod driver;
mod manifest;
#[cfg(windows)]
mod native;
mod verify;

use std::path::Path;

pub(crate) use self::browser::ThemeLaunch;
pub(crate) use self::driver::launch;
#[cfg(windows)]
use self::native::NativeRepaint;

/// Off Windows there is no repaint library, so there is never one to hold.
#[cfg(not(windows))]
#[derive(Debug)]
enum NativeRepaint {}

#[cfg(not(windows))]
impl NativeRepaint {
    fn repaint(&self) {
        match *self {}
    }
}

#[cfg(windows)]
async fn start_native_repaint(pid: u32, profile: &Path) -> Option<NativeRepaint> {
    NativeRepaint::start(pid, profile).await
}

#[cfg(not(windows))]
async fn start_native_repaint(_pid: u32, _profile: &Path) -> Option<NativeRepaint> {
    None
}
