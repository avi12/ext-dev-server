//! The hot loop of the extension dev server: watch the project, rebuild on save and swap the
//! rebuilt content scripts into the open pages over the browser's own debugging protocol. Pages
//! never reload, and the extension only for an output that can't be swapped.

pub mod changes;
pub mod content_scripts;
pub mod driver;
pub mod error;
pub mod jobs;
pub mod orchestrator;
pub mod pages;
pub mod refresh;
pub mod resume;
pub mod stage;
pub mod swap;
pub mod types;

pub use error::{Error, Result};
