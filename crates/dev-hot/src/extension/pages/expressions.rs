//! The JavaScript an open extension page is handed, evaluated in its own context over the debugging
//! protocol.

use crate::error::Result;

/// Reads the page's scroll position as `[x, y]`.
pub(crate) const SCROLL_POSITION: &str = "[scrollX, scrollY]";
/// Reloads a frame the protocol can't reload as a target of its own.
pub(crate) const RELOAD: &str = "location.reload()";
/// True in a page that runs a hot bundle, whose banner defines the HMR runtime.
pub(crate) const RUNS_HOT_BUNDLE: &str = "Boolean(globalThis.__extDevHot)";
/// What a hot update expression answers once the component is swapped.
pub(crate) const HOT_APPLIED: &str = "ok";
/// Closes a page the extension keeps alive; the extension makes it again on demand.
pub(crate) const CLOSE: &str = "close()";
/// The query a swapped stylesheet is requested with, so the browser can't hand back its cached copy.
const STYLE_STAMP_QUERY: &str = "ext-dev-style";
/// How long a reloaded page has to grow tall enough to scroll back to where it was.
const SCROLL_RESTORE_MILLISECONDS: u32 = 3000;

/// Puts the rebuilt `stylesheets` (paths in the build) in place of the page's own: each new
/// `<link>` goes in beside the old ones, which are removed once every new one has loaded, so the
/// page never shows unstyled.
pub(super) fn swap_styles(stylesheets: &[String], stamp: u64) -> Result<String> {
    let hrefs = serde_json::to_string(stylesheets)?;
    Ok(format!(
        r#"(() => {{
  const ownOrigin = location.origin + "/";
  const elOldLinks = [...document.querySelectorAll('link[rel="stylesheet"]')].filter(elLink => elLink.href.startsWith(ownOrigin));
  const elAnchor = elOldLinks.at(-1);
  const loads = {hrefs}.map(href => {{
    const elLink = document.createElement("link");
    elLink.rel = "stylesheet";
    elLink.href = "/" + href + "?{STYLE_STAMP_QUERY}={stamp}";
    const loaded = new Promise(resolve => {{
      elLink.addEventListener("load", resolve, {{ once: true }});
      elLink.addEventListener("error", resolve, {{ once: true }});
    }});
    if (elAnchor) elAnchor.after(elLink); else document.head.append(elLink);
    return loaded;
  }});
  Promise.all(loads).then(() => {{ for (const elLink of elOldLinks) elLink.remove(); }});
  return loads.length;
}})()"#
    ))
}

/// Runs as the reloaded document starts: once it has loaded, scrolls back to `[x, y]`, retrying each
/// frame while the page is still too short to get there.
pub(crate) fn restore_scroll(x: f64, y: f64) -> String {
    format!(
        r#"(() => {{
  const deadline = performance.now() + {SCROLL_RESTORE_MILLISECONDS};
  const step = () => {{
    scrollTo({x}, {y});
    const isShort = scrollX < {x} || scrollY < {y};
    if (isShort && performance.now() < deadline) requestAnimationFrame(step);
  }};
  addEventListener("load", () => requestAnimationFrame(step), {{ once: true }});
}})()"#
    )
}

#[cfg(test)]
mod tests {
    use crate::extension::pages::expressions::*;

    #[test]
    fn swapped_stylesheets_bust_the_cache() -> Result<()> {
        const STAMP: u64 = 7;
        let expression = swap_styles(&["assets/popup-A.css".to_owned()], STAMP)?;
        assert!(expression.contains(r#"["assets/popup-A.css"]"#));
        assert!(expression.contains("?ext-dev-style=7"));
        Ok(())
    }

    #[test]
    fn the_scroll_position_is_written_into_the_restore() {
        const SCROLLED_DOWN: f64 = 1200.5;
        let script = restore_scroll(0.0, SCROLLED_DOWN);
        assert!(script.contains("scrollTo(0, 1200.5)"));
    }
}
