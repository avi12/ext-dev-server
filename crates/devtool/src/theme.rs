//! Live repaint of a theme (a manifest `theme` key and no code). The browser's own driver puts the
//! rebuilt theme in place; on Chromium under Windows the repaint library, loaded into the browser
//! the server launched, then has the browser's own theme-change handling repaint every frame.

mod driver;
#[cfg(windows)]
mod native;

pub(crate) use self::driver::ThemeDriver;
#[cfg(windows)]
pub(crate) use self::native::NativeRepaint;

/// Off Windows there is no repaint library, so there is never one to hold.
#[cfg(not(windows))]
#[derive(Debug)]
pub(crate) enum NativeRepaint {}

#[cfg(not(windows))]
impl NativeRepaint {
    pub(crate) fn repaint(&self) {
        match *self {}
    }
}
