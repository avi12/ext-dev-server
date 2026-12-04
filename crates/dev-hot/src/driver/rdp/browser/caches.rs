//! Firefox keeps the images a document loaded and hands them to the next request for the same
//! address, so the parent process's privileged console empties that cache.

use crate::driver::rdp::browser::process_script::parent_console;
use crate::driver::rdp::evaluate;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;

/// Empties the image cache of every process.
const CLEAR_IMAGES_EXPRESSION: &str =
    r#"ChromeUtils.clearResourceCache({ types: ["image"] }), true"#;

/// Has every document read its images from disk again.
pub(in crate::driver::rdp) async fn forget_images(connection: &Connection) -> Result<()> {
    let console = parent_console(connection).await?;
    let reply = evaluate(connection, &console, CLEAR_IMAGES_EXPRESSION).await?;
    reply.checked().map(drop)
}
