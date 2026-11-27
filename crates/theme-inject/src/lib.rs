//! The dev server's side of the theme repaint library: the names the library and the dev server
//! agree on, and on Windows loading it into the browser process the dev server launched, signalling
//! it and letting it unload. Nothing here finds a browser by name: the caller hands over the id of
//! the process it started.

pub mod names;
#[cfg(windows)]
mod remote;

#[cfg(windows)]
pub use remote::{inject, is_module_loaded, signal, wait_until_unloaded, InjectError};
