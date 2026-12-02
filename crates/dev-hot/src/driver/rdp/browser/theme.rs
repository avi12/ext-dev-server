//! A rebuilt theme as Firefox takes it: installed as a different add-on, which Firefox switches to
//! as a whole, after which the one it replaces is uninstalled. Installing the same add-on again
//! would keep the pictures its windows already drew.

use crate::driver::rdp::browser::process_script::parent_console;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::{evaluate_awaited, field, RdpClient};
use crate::error::{Error, Result};
use crate::extension::stage::{Stages, ThemeIdentity};

const KEPT_PLACEHOLDER: &str = "__KEPT__";
/// Runs in the parent process. The dev profile's only temporary themes are the server's.
const UNINSTALL_OTHERS: &str = r#"(async () => {
  const { AddonManager } =
    ChromeUtils.importESModule("resource://gre/modules/AddonManager.sys.mjs");
  const themes = await AddonManager.getAddonsByTypes(["theme"]);
  await Promise.all(themes
    .filter(theme => theme.temporarilyInstalled && theme.id !== __KEPT__)
    .map(theme => theme.uninstall()));
})()"#;

impl RdpClient {
    /// Installs the theme built in the extension's folder as a copy of its own in `stages`.
    pub(in crate::driver::rdp) async fn switch_theme(&self, stages: &Stages) -> Result<()> {
        let copy = stages.stage(&self.extension_directory, ThemeIdentity::GeckoId)?;
        let id = self
            .install_temporary_addon(&copy.to_string_lossy())
            .await?;
        // The theme is in place either way
        match self.uninstall_other_themes(&id).await {
            Ok(()) => stages.discard_all_but(&copy),
            Err(error) => tracing::warn!("replaced themes stay installed for now: {error}"),
        }
        Ok(())
    }

    async fn uninstall_other_themes(&self, kept: &str) -> Result<()> {
        let mut connection = Connection::open(self.port).await?;
        let console = parent_console(&mut connection).await?;
        let script = UNINSTALL_OTHERS.replace(KEPT_PLACEHOLDER, &serde_json::to_string(kept)?);
        let reply = evaluate_awaited(&mut connection, &console, &script).await?;
        if let Some(thrown) = field(&reply, "exceptionMessage") {
            return Err(Error::Protocol(thrown.to_owned()));
        }
        Ok(())
    }
}
