//! Where a browser's `/json` endpoints are served: its own debug port, or the bridge to a browser
//! the dev server didn't launch, which answers only under a secret path.

use crate::types::Port;

/// A debug port, and the path its `/json` endpoints are served under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub(in crate::driver::cdp) port: Port,
    pub(in crate::driver::cdp) base: String,
}

impl From<Port> for Endpoint {
    fn from(port: Port) -> Self {
        Self {
            port,
            base: String::new(),
        }
    }
}
