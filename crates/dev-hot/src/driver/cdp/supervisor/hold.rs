//! The browser-wide connection as it stands before the extension is loaded. Chrome holds only the
//! requests of a worker that started after `Fetch.enable`, and only pauses a target that started
//! after the auto-attach, so both are asked for before there is an extension to load.

use std::sync::Arc;

use tokio::sync::mpsc;

use crate::continuity::resume::{Cache, RestartSettings, ResumeSettings};
use crate::driver::cdp::supervisor::wire::connection::{Connection, Event};
use crate::driver::cdp::supervisor::wire::events::auto_attach_parameters;
use crate::driver::cdp::supervisor::{browser_address, requests::intercept};
use crate::driver::cdp::Endpoint;
use crate::error::Result;

/// A browser whose new targets and requests are held for a supervisor to come. Their events wait
/// for it; dropping this closes the connection, which lets them all go.
#[derive(Debug)]
pub struct LoadHold {
    pub(super) endpoint: Endpoint,
    pub(super) connection: Arc<Connection>,
    pub(super) events: mpsc::UnboundedReceiver<Event>,
    pub(super) resume: Option<Cache>,
    pub(super) restart: RestartSettings,
}

/// Holds what the browser on `endpoint` starts from now on, and the downloads `resume` names.
pub(in crate::driver::cdp) async fn hold(
    endpoint: Endpoint,
    resume: ResumeSettings,
) -> Result<LoadHold> {
    let web_socket_debugger_url = browser_address(&endpoint).await?;
    let (connection, events) = Connection::open(&web_socket_debugger_url).await?;
    connection
        .call(None, "Target.setAutoAttach", auto_attach_parameters())
        .await?;
    let restart = resume.restart.clone();
    let resume = resume.is_carrying().then(|| Cache::new(resume));
    if let Some(parameters) = intercept::patterns(None, resume.as_ref()) {
        connection.call(None, "Fetch.enable", parameters).await?;
    }
    Ok(LoadHold {
        endpoint,
        connection,
        events,
        resume,
        restart,
    })
}
