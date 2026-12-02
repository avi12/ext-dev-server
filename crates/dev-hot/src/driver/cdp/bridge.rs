//! A browser the dev server didn't launch, such as the one in daily use with its remote debugging
//! switched on. It takes one WebSocket for the whole browser, asks its user to allow each new one,
//! and serves no `/json` endpoints. So one connection is held (`upstream`) and the endpoints and
//! per-target sockets of a debug port are served on top of it (`server`), on a loopback port that
//! answers only under a secret path, so no other program or web page rides on the permission.

mod extensions_page;
mod server;
mod upstream;

use std::path::Path;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio_util::sync::{CancellationToken, DropGuard};

use self::upstream::Upstream;
use crate::driver::cdp::{Endpoint, ExtensionLoader};
use crate::driver::net::LOOPBACK;
use crate::error::Result;
use crate::types::Port;

/// The held connection and the port that serves it; dropping it stops serving and disconnects.
#[derive(Debug)]
pub struct Bridge {
    upstream: Arc<Upstream>,
    endpoint: Endpoint,
    _serving: DropGuard,
}

impl Bridge {
    /// Connects to the browser's own WebSocket at `url`, waiting for its user to allow it.
    pub async fn open(url: &str) -> Result<Self> {
        let upstream = Upstream::open(url).await?;
        let listener = TcpListener::bind((LOOPBACK, 0)).await?;
        let port = Port::new(listener.local_addr()?.port())?;
        let endpoint = Endpoint {
            port,
            base: server::secret_path(),
        };
        let serving = CancellationToken::new();
        tokio::spawn(server::serve(
            listener,
            Arc::clone(&upstream),
            endpoint.clone(),
            serving.clone(),
        ));
        Ok(Self {
            upstream,
            endpoint,
            _serving: serving.drop_guard(),
        })
    }

    /// Where a [`crate::driver::cdp::CdpClient`] reaches the browser.
    pub fn endpoint(&self) -> Endpoint {
        self.endpoint.clone()
    }

    /// The id of the extension loaded unpacked from `directory`. While there is none, the
    /// extensions page stays open in front and `when_missing` runs; the answer comes as soon as
    /// the folder is loaded there.
    pub async fn unpacked_extension(
        &self,
        directory: &Path,
        when_missing: impl FnOnce(),
    ) -> Result<String> {
        extensions_page::unpacked_extension(&self.upstream, directory, when_missing).await
    }

    /// Reloads the extension `id` as the extensions page's reload button does.
    pub fn loader(&self, id: &str) -> ExtensionLoader {
        let (loader, requests) = ExtensionLoader::channel();
        let upstream = Arc::clone(&self.upstream);
        tokio::spawn(extensions_page::serve_loads(
            upstream,
            id.to_owned(),
            requests,
        ));
        loader
    }

    /// Resolves once the browser closes the connection.
    pub async fn closed(&self) {
        self.upstream.closed().await;
    }
}
