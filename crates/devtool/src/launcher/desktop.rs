//! `--hidden-desktop`: the dev server runs itself again on a private desktop, so the headed
//! browser it launches can't take the foreground.

use crate::error::Result;

pub(super) const HIDDEN_DESKTOP_FLAG: &str = "--hidden-desktop";

/// Runs this very command, without the flag, on a private desktop, and waits for it.
#[cfg(windows)]
pub(super) async fn run_hidden() -> Result<()> {
    use std::ffi::OsString;

    use crate::error::Error;

    let executable = std::env::current_exe()?.into_os_string();
    let arguments: Vec<OsString> = std::iter::once(executable)
        .chain(
            std::env::args_os()
                .skip(1)
                .filter(|argument| argument != HIDDEN_DESKTOP_FLAG),
        )
        .collect();
    let mut running =
        tokio::task::spawn_blocking(move || private_desktop::run_on_private_desktop(&arguments));
    let code = loop {
        tokio::select! {
            outcome = &mut running => break outcome
                .map_err(|error| Error::Tool(format!("waiting on the private desktop: {error}")))??,
            // The server on the desktop shares this console and stops itself on Ctrl+C
            _ = tokio::signal::ctrl_c() => {}
        }
    };
    let is_failed = code != 0;
    if is_failed {
        return Err(Error::Tool(format!(
            "the server on the private desktop exited with code {code}"
        )));
    }
    Ok(())
}

#[cfg(not(windows))]
pub(super) async fn run_hidden() -> Result<()> {
    Err(crate::error::Error::Tool(format!(
        "{HIDDEN_DESKTOP_FLAG} needs Windows"
    )))
}
