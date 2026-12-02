//! Loading an unpacked extension is how Chromium reloads it, and only the process holding the
//! browser's debugging pipe may ask for that, or to uninstall one. The client sends it a request,
//! it answers.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use crate::driver::net::within;
use crate::error::{Error, Result};

const LOAD_TIMEOUT: Duration = Duration::from_secs(10);

/// What the pipe's holder is asked to do.
#[derive(Debug)]
pub enum PipeCommand {
    /// Load the extension in this folder, or in the one the browser started with.
    Load(Option<PathBuf>),
    /// Uninstall the extension of this id.
    Uninstall(String),
}

/// One command, answered with the id of the extension it concerned, or with why the browser
/// refused.
#[derive(Debug)]
pub struct LoadRequest {
    /// What to do.
    pub command: PipeCommand,
    /// Where the browser's answer goes.
    pub answer: oneshot::Sender<std::result::Result<String, String>>,
}

/// The client's end: asks whoever holds the pipe to load or uninstall an extension.
#[derive(Debug, Clone)]
pub struct ExtensionLoader(mpsc::Sender<LoadRequest>);

impl ExtensionLoader {
    /// The loader and the requests the pipe's holder serves.
    pub fn channel() -> (Self, mpsc::Receiver<LoadRequest>) {
        let (sender, receiver) = mpsc::channel(1);
        (Self(sender), receiver)
    }

    /// Loads the extension again.
    pub async fn load(&self) -> Result<()> {
        self.request(PipeCommand::Load(None)).await.map(drop)
    }

    /// Loads the extension in `directory`; returns its id.
    pub async fn load_from(&self, directory: &Path) -> Result<String> {
        let command = PipeCommand::Load(Some(directory.to_path_buf()));
        self.request(command).await
    }

    /// Uninstalls the extension of `id`.
    pub async fn uninstall(&self, id: &str) -> Result<()> {
        let command = PipeCommand::Uninstall(id.to_owned());
        self.request(command).await.map(drop)
    }

    async fn request(&self, command: PipeCommand) -> Result<String> {
        let closed = || Error::Protocol("the debugging pipe is closed".to_owned());
        let (answer, answered) = oneshot::channel();
        let request = LoadRequest { command, answer };
        self.0.send(request).await.map_err(|_unsent| closed())?;
        let waiting = async { answered.await.map_err(|_dropped| closed()) };
        within(LOAD_TIMEOUT, "the browser's answer over its pipe", waiting)
            .await?
            .map_err(Error::Refused)
    }
}
