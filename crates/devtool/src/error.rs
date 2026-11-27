//! The one error type of the dev server's tooling.

use thiserror::Error;

use crate::process::ProcessError;

/// Everything that can go wrong in a tool command.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// The shared protocol or file-watching library failed.
    #[error(transparent)]
    Library(#[from] dev_hot::Error),
    /// A program failed.
    #[error(transparent)]
    Process(#[from] ProcessError),
    /// A file, socket or pipe failed.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// JSON did not parse or did not match its type.
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    /// The project's `devserver.toml` is invalid.
    #[error("config: {0}")]
    Config(String),
    /// The extension's build failed.
    #[error("{0}")]
    Build(String),
    /// The browser could not be found, started or reached.
    #[error("browser: {0}")]
    Browser(String),
    /// The Android device is missing, ambiguous or answered something unexpected.
    #[error("android: {0}")]
    Device(String),
    /// A project's own tool step failed.
    #[error("{0}")]
    Tool(String),
    /// The tracing subscriber could not be installed.
    #[error("logging: {0}")]
    Logging(String),
}

/// The result of a tool command.
pub type Result<T> = std::result::Result<T, Error>;
