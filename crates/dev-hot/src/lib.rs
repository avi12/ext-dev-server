//! The hot loop of the extension dev server: watch the project, rebuild on save and swap the
//! rebuilt content scripts into the open pages over the browser's own debugging protocol. Pages
//! never reload, and the extension only for an output that can't be swapped.

pub mod backoff;
pub mod changes;
pub mod continuity;
pub mod driver;
pub mod error;
pub mod extension;
pub mod orchestrator;
pub mod types;

pub use error::{Error, Result};
