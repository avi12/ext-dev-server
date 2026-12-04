//! The messages for extension pages opened after a rebuild: a script of the dev build's own, ahead
//! of each page's first one.

use std::path::Path;

use crate::error::Result;
use crate::extension::refresh::PageRefresh;

/// The script in the build output every page then loads first.
pub(super) const PAGE_MESSAGES_FILE: &str = "devserver-i18n.js";

const SCRIPT_OPENING: &str = "<script";

/// `html` loading the messages script ahead of its first script; `None` when it already does or
/// runs none.
fn with_messages_script(html: &str) -> Option<String> {
    let tag = format!("<script src=\"/{PAGE_MESSAGES_FILE}\"></script>");
    if html.contains(&tag) {
        return None;
    }
    let (before, after) = html.split_at_checked(html.find(SCRIPT_OPENING)?)?;
    Some(format!("{before}{tag}{after}"))
}

fn write_script(output_directory: &Path, text: &str) -> Result<()> {
    Ok(std::fs::write(
        output_directory.join(PAGE_MESSAGES_FILE),
        text,
    )?)
}

/// Writes `expression` as the messages script and has every page of the build load it.
pub(super) fn write_page_messages(refresh: &PageRefresh, expression: &str) -> Result<()> {
    write_script(&refresh.output_directory, expression)?;
    for page in &refresh.pages {
        let path = refresh.output_directory.join(&page.file);
        let html = std::fs::read_to_string(&path)?;
        if let Some(tagged) = with_messages_script(&html) {
            std::fs::write(&path, tagged)?;
        }
    }
    Ok(())
}

/// Empties a messages script left in the build, which pages the build did not rewrite still load.
pub(super) fn clear_page_messages(refresh: &PageRefresh) -> Result<()> {
    let is_written = refresh.output_directory.join(PAGE_MESSAGES_FILE).is_file();
    if !is_written {
        return Ok(());
    }
    write_script(&refresh.output_directory, "")
}

#[cfg(test)]
mod tests {
    use crate::orchestrator::overlay::pages::with_messages_script;

    #[test]
    fn the_messages_script_goes_ahead_of_the_first_script_once() {
        let html = "<head><script type=\"module\" src=\"a.js\"></script></head>";
        let tagged = with_messages_script(html).unwrap_or_default();
        let expected = "<head><script src=\"/devserver-i18n.js\"></script><script type";
        assert!(tagged.starts_with(expected));
        assert_eq!(with_messages_script(&tagged), None);
        assert_eq!(with_messages_script("<p>no script</p>"), None);
    }
}
