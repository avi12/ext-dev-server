//! Loading the unpacked extension again is how Chromium reloads it, and only the process holding
//! the browser's debugging pipe may ask for that. The client sends it a request, it answers.

use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use crate::driver::net::within;
use crate::error::{Error, Result};

const LOAD_TIMEOUT: Duration = Duration::from_secs(10);

/// One request to load the extension again, answered with why the browser refused, if it did.
pub type LoadRequest = oneshot::Sender<std::result::Result<(), String>>;

/// The client's end: asks whoever holds the pipe to load the extension again.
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
        let closed = || Error::Protocol("the debugging pipe is closed".to_owned());
        let (answer, answered) = oneshot::channel();
        self.0.send(answer).await.map_err(|_unsent| closed())?;
        let waiting = async { answered.await.map_err(|_dropped| closed()) };
        within(LOAD_TIMEOUT, "the extension to load", waiting)
            .await?
            .map_err(|refusal| Error::Protocol(format!("loading the extension: {refusal}")))
    }
}
