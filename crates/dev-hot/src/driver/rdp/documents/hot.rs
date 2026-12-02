//! Hot pages on Firefox. RDP can't hold a page's requests, so each hot page's bundle is written
//! over its built entry script in the folder the add-on is read from: a page that loads from then on
//! gets it as the extension's own file, which its `script-src 'self'` runs. The next build writes
//! the built script back before the bundle replaces it again.

use base64::prelude::{Engine, BASE64_STANDARD};

use crate::driver::rdp::RdpClient;
use crate::error::{Error, Result};

impl RdpClient {
    /// Writes the latest hot bundles, if any are served, into the build.
    pub(in crate::driver::rdp) fn write_hot_scripts(&self) -> Result<()> {
        let Some(scripts) = self.hot.get().and_then(|served| served.borrow().clone()) else {
            return Ok(());
        };
        for (path, body) in scripts.iter() {
            let bytes = BASE64_STANDARD
                .decode(body.as_bytes())
                .map_err(|error| Error::HotCompile(format!("the bundle of {path}: {error}")))?;
            std::fs::write(self.extension_directory.join(path), bytes)?;
        }
        Ok(())
    }
}
