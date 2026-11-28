//! What a build did to the running browser, and the log line saying so.

use crate::error::Result;

/// What a build did to the running browser.
pub(super) enum Applied {
    Nothing,
    Repainted,
    Swapped {
        pages: usize,
        extension_pages: usize,
    },
    Reloaded {
        cause: String,
        pages: usize,
    },
    Held {
        cause: String,
    },
}

pub(super) fn report(outcome: Result<Applied>, seconds: f32) {
    match outcome {
        Ok(Applied::Nothing) => tracing::info!("No effective output change ({seconds:.1}s)"),
        Ok(Applied::Repainted) => tracing::info!("Repainted the theme ({seconds:.1}s)"),
        Ok(Applied::Swapped {
            pages,
            extension_pages,
        }) => tracing::info!(
            "Hot swapped, {pages} open page(s) and {extension_pages} extension page(s) included ({seconds:.1}s)"
        ),
        Ok(Applied::Reloaded { cause, pages }) => tracing::info!(
            "{cause} can't be hot swapped - reloaded the extension and swapped {pages} open page(s) ({seconds:.1}s)"
        ),
        Ok(Applied::Held { cause }) => tracing::info!(
            "{cause} can't be hot swapped and a job is running - the extension reloads once it ends ({seconds:.1}s)"
        ),
        Err(error) => tracing::error!("Rebuild failed: {error}"),
    }
}
