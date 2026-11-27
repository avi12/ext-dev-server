//! The theme repaint library. The dev server loads a staged copy of it into the browser process it
//! launched; it reads its session from its own file name, opens two events private to that session
//! and process, and on the repaint event hands every window of the browser the notifications
//! Windows sends when the system theme changes, so the browser's own theme-change handling
//! re-reads the theme and repaints every frame. On the unload event it closes its events and
//! unloads itself.

#[cfg(windows)]
mod library;
#[cfg(windows)]
mod repaint;
