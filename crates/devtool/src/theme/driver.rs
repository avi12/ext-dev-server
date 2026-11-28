//! The browser's driver with the repaint library's step added after a theme is put in place.

use std::sync::Arc;

use dev_hot::content_scripts::ContentScriptEntry;
use dev_hot::driver::BrowserDriver;
use dev_hot::pages::hot::ServedScripts;
use dev_hot::pages::PagePlan;
use dev_hot::refresh::{PageRefresh, Script};
use dev_hot::swap::SwapSettings;
use serde_json::Value;

use crate::theme::NativeRepaint;

/// A driver whose theme repaint also signals the repaint library, when one is loaded.
#[derive(Clone)]
pub(crate) struct ThemeDriver<D> {
    pub(crate) inner: D,
    pub(crate) native: Option<Arc<NativeRepaint>>,
}

impl<D: BrowserDriver> BrowserDriver for ThemeDriver<D> {
    fn is_extension_reachable(&self) -> bool {
        self.inner.is_extension_reachable()
    }

    fn is_load_intercepted(&self) -> bool {
        self.inner.is_load_intercepted()
    }

    fn is_reload_restarting_scripts(&self) -> bool {
        self.inner.is_reload_restarting_scripts()
    }

    fn intercept_loads(&self, swapped: Option<Arc<PageRefresh>>) {
        self.inner.intercept_loads(swapped);
    }

    async fn swap_background(
        &self,
        background: &Script,
        settings: &SwapSettings,
    ) -> dev_hot::Result<bool> {
        self.inner.swap_background(background, settings).await
    }

    async fn is_busy(&self, probe: &str) -> dev_hot::Result<bool> {
        self.inner.is_busy(probe).await
    }

    async fn redraw_icon(&self) -> dev_hot::Result<bool> {
        self.inner.redraw_icon().await
    }

    async fn reload_extension(&self, loaded: &PageRefresh) -> dev_hot::Result<usize> {
        self.inner.reload_extension(loaded).await
    }

    async fn publish_build(&self) -> dev_hot::Result<()> {
        self.inner.publish_build().await
    }

    async fn refresh_pages(&self, refresh: &PageRefresh) -> dev_hot::Result<usize> {
        self.inner.refresh_pages(refresh).await
    }

    fn serve_hot_scripts(&self, scripts: ServedScripts) -> bool {
        self.inner.serve_hot_scripts(scripts)
    }

    async fn refresh_extension_pages(&self, plan: &PagePlan) -> dev_hot::Result<usize> {
        self.inner.refresh_extension_pages(plan).await
    }

    async fn evaluate_in_background(&self, expression: &str) -> dev_hot::Result<Option<Value>> {
        self.inner.evaluate_in_background(expression).await
    }

    async fn registered_content_scripts(&self) -> dev_hot::Result<Vec<ContentScriptEntry>> {
        self.inner.registered_content_scripts().await
    }

    async fn repaint_theme(&self, theme: &PageRefresh) -> dev_hot::Result<()> {
        self.inner.repaint_theme(theme).await?;
        if let Some(native) = &self.native {
            native.repaint();
        }
        Ok(())
    }
}
