//! A document keeps the files it already loaded, an image above all, and hands them to the next
//! request for the same address without reading them again.

use serde_json::json;

use crate::driver::cdp::protocol::{Method, NoParams};
use crate::driver::cdp::session::Session;
use crate::error::Result;

impl Session {
    /// Has the documents of the target at `url` drop what they cached, by turning their cache off
    /// and on again.
    pub(in crate::driver::cdp) async fn forget_cached_files(url: &str) -> Result<()> {
        let mut session = Self::open(url).await?;
        let outcome = session.toggle_cache().await;
        session.close().await;
        outcome
    }

    async fn toggle_cache(&mut self) -> Result<()> {
        self.call(Method::NetworkEnable, &NoParams {}).await?;
        for is_disabled in [true, false] {
            let parameters = json!({ "cacheDisabled": is_disabled });
            self.call(Method::NetworkSetCacheDisabled, &parameters)
                .await?;
        }
        Ok(())
    }
}
