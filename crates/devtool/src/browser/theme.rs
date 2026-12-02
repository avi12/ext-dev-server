//! Live repaint of a theme (a manifest `theme` key and no code) in Chromium. Each rebuild is
//! checked, loaded into the running browser as a theme of its own and confirmed painted; a browser
//! that doesn't take it is relaunched on it.

mod browser;
mod driver;
mod manifest;
mod verify;

pub(crate) use self::browser::ThemeLaunch;
pub(crate) use self::driver::launch;
