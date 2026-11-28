//! The dev server's side of the theme repaint library: the names the library and the dev server
//! agree on, and on Windows loading it into the browser process the dev server launched, signalling
//! it and letting it unload. Nothing here finds a browser by name: the caller hands over the id of
//! the process it started. Running the dev server on a private desktop lives here too, being
//! Win32 as well.

#[cfg(windows)]
mod desktop;
pub mod names;
#[cfg(windows)]
mod remote;

#[cfg(windows)]
pub use desktop::run_on_private_desktop;
#[cfg(windows)]
pub use remote::{inject, is_module_loaded, signal, wait_until_unloaded, InjectError};
