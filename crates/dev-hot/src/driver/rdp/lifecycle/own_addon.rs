//! The add-on this server installed, told apart from any other temporary one Firefox still holds:
//! Firefox for Android keeps running between sessions, with their add-ons installed.

use std::borrow::Cow;

use crate::driver::rdp::browser::process_script::parent_console;
use crate::driver::rdp::evaluate;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;

/// Stands for that add-on's id in JavaScript sent to Firefox, `''` before an install.
pub(in crate::driver::rdp) const OWN_ADDON: &str = "__OWN_ADDON__";
/// Reads the id in either process. Scripts carry it inside string literals, so it has no double
/// quote or backslash.
const READ_ID: &str = "((Services.appinfo.processType ? Services.cpmm : Services.ppmm)\
    .sharedData.get('ext-dev-server/addon') ?? '')";
const REMEMBER_EXPRESSION: &str = r"(() => {
  Services.ppmm.sharedData.set('ext-dev-server/addon', __ID__);
  Services.ppmm.sharedData.flush();
  return true;
})()";

/// `expression` as Firefox takes it.
pub(in crate::driver::rdp) fn expanded(expression: &str) -> Cow<'_, str> {
    if !expression.contains(OWN_ADDON) {
        return Cow::Borrowed(expression);
    }
    Cow::Owned(expression.replace(OWN_ADDON, READ_ID))
}

/// Keeps `id` in the browser, where every process reads it.
pub(in crate::driver::rdp) async fn remember(connection: &Connection, id: &str) -> Result<()> {
    let expression = REMEMBER_EXPRESSION.replace("__ID__", &serde_json::to_string(id)?);
    let console = parent_console(connection).await?;
    let reply = evaluate(connection, &console, &expression).await?;
    reply.checked().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_expanded_read_fits_inside_a_string_literal() {
        let expression = expanded("find(policy => policy.id === __OWN_ADDON__)");
        assert!(!expression.contains(OWN_ADDON));
        assert!(!expression.contains(['"', '\\']));
    }
}
