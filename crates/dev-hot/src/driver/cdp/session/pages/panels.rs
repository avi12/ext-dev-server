//! Taking a `devtools_page`'s panels and sidebar panes out of `DevTools` ahead of its reload.
//! `DevTools` keeps a panel by extension and title, answers creating it again as done and goes on
//! sending its events to the document that is gone, and no extension API removes one. So the front
//! end drops them itself, and the reloaded page creates them afresh where they were, the one on
//! show shown again. The inspected page is not touched.

use serde::Serialize;
use serde_json::Value;

use crate::driver::cdp::protocol::EvaluateParams;
use crate::driver::cdp::session::Session;
use crate::error::Result;

/// The sidebar pane the leaving page adds, which tells the front end which panels are its own.
const MARKER: &str = "ext-dev-server-release";

/// Called with [`MARKER`] in an extension page: adds the marker pane when the page is the
/// manifest's `devtools_page`, and tells whether it was.
const MARK: &str = r"(async marker => {
  const declared = globalThis.chrome?.runtime?.getManifest?.().devtools_page;
  const panels = globalThis.chrome?.devtools?.panels;
  const isDevtoolsPage = Boolean(declared && panels) && new URL(declared, location.origin).pathname === location.pathname;
  if (isDevtoolsPage) await new Promise(done => panels.elements.createSidebarPane(marker, () => done()));
  return isDevtoolsPage;
})";

/// Called with [`MARKER`] in a `DevTools` front end: removes every panel and sidebar pane of the
/// document that added the marker, and answers how many.
const RELEASE: &str = r#"(async marker => {
  const common = await import("./panels/common/common.js");
  const ui = await import("./ui/legacy/legacy.js");
  const server = common.ExtensionServer.ExtensionServer.instance();
  const panes = server.sidebarPanes();
  const clientOf = id => /^extension-(?:panel|sidebar)-(.*)_\d+$/.exec(id)?.[1];
  const clients = new Set([...server.clientObjects].filter(([, object]) => object.viewId?.() === marker).map(([id]) => clientOf(id)));
  const released = [...server.clientObjects].filter(([id]) => clients.has(clientOf(id)));
  if (!released.length) return 0;
  const inspector = ui.InspectorView.InspectorView.instance();
  const locations = [inspector.tabbedLocation, inspector.drawerTabbedLocation];
  const sidebars = new Set(released.map(([, object]) => object.panelName?.()));
  for (const [, object] of released) {
    const at = panes.indexOf(object);
    if (at >= 0) panes.splice(at, 1);
  }
  if (sidebars.has("elements")) {
    const elements = await import("./panels/elements/elements.js");
    locations.push(elements.ElementsPanel.ElementsPanel.instance().sidebarPaneView);
  }
  if (sidebars.has("sources")) {
    const sources = await import("./panels/sources/sources.js");
    locations.push(sources.SourcesPanel.SourcesPanel.instance().sidebarPaneStack);
  }
  const views = ui.ViewManager.ViewManager.instance().views;
  const gone = new Set(released.map(([, object]) => object.viewId()));
  gone.delete(marker);
  for (const location of locations) {
    const selected = location?.tabbedPane?.().selectedTabId;
    if (!gone.has(selected)) continue;
    const append = location.appendView;
    location.appendView = function (view, ...rest) {
      append.call(this, view, ...rest);
      if (view.viewId() !== selected) return;
      location.appendView = append;
      this.tabbedPane().selectTab(selected);
    };
  }
  for (const [id, object] of released) {
    for (const location of locations) location?.removeView(object);
    if (views.get(object.viewId()) === object) views.delete(object.viewId());
    // A panel hides rather than leaves when detached, which would keep its document running
    object.panel?.detach(true);
    object.extensionView?.detach(true);
    server.clientObjects.delete(id);
  }
  return released.length;
})"#;

fn call_with_marker<Marker: Serialize + ?Sized>(function: &str, marker: &Marker) -> Result<String> {
    Ok(format!("{function}({})", serde_json::to_string(marker)?))
}

async fn release_in(front_end: &str, expression: &str) -> Result<()> {
    let mut session = Session::open(front_end).await?;
    let outcome = session
        .evaluated(&EvaluateParams::awaited(expression))
        .await;
    session.close().await;
    outcome.map(drop)
}

impl Session {
    /// When the target is the extension's `devtools_page`, has each `DevTools` window of
    /// `front_ends` drop what it created. A front end that has changed beyond this keeps them.
    pub(super) async fn release_panels(&mut self, front_ends: &[String]) -> Result<()> {
        if front_ends.is_empty() {
            return Ok(());
        }
        let mark = call_with_marker(MARK, MARKER)?;
        let marked = self.evaluated(&EvaluateParams::awaited(&mark)).await?;
        let is_devtools_page = marked.value == Some(Value::Bool(true));
        if !is_devtools_page {
            return Ok(());
        }
        let release = call_with_marker(RELEASE, MARKER)?;
        for front_end in front_ends {
            if let Err(error) = release_in(front_end, &release).await {
                tracing::warn!("DevTools keeps the earlier panels until it reopens: {error}");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::session::pages::panels::*;

    #[test]
    fn the_marker_is_handed_over_quoted() -> Result<()> {
        assert_eq!(call_with_marker("(f)", "a\"b")?, r#"(f)("a\"b")"#);
        Ok(())
    }
}
