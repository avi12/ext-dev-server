//! The browser extension dev server: builds the extension, launches an isolated muted browser with
//! it and hot swaps every rebuild into the running browser. A project's own Rust tooling links this
//! library for its shared pieces (process runs, the `.crx` packer, the dev log).

mod browser;
pub mod crx;
mod error;
mod launcher;
pub mod process;
mod profile;
pub mod project;
mod snapshot;

pub use browser::Browser;
pub use error::{Error, Result};
pub use launcher::{log_event, run as run_dev, DevArgs};
