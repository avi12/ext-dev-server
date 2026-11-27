//! The browser's driver with the repaint library's step added after a theme is put in place.

use std::sync::Arc;

use dev_hot::driver::BrowserDriver;
use dev_hot::refresh::{PageRefresh, Script};

use crate::theme::NativeRepaint;

/// A driver whose theme repaint also signals the repaint library, when one is loaded.
pub(crate) struct ThemeDriver<D> {
    pub(crate) inner: D,
    pub(crate) native: Option<NativeRepaint>,
}

impl<D: BrowserDriver> BrowserDriver for ThemeDriver<D> {
    fn is_extension_reachable(&self) -> bool {
        self.inner.is_extension_reachable()
    }

    fn is_load_intercepted(&self) -> bool {
        self.inner.is_load_intercepted()
    }

    fn intercept_loads(&self, swapped: Option<Arc<PageRefresh>>) {
        self.inner.intercept_loads(swapped);
    }

    async fn swap_background(&self, background: &Script) -> dev_hot::Result<bool> {
        self.inner.swap_background(background).await
    }

    async fn redraw_icon(&self) -> dev_hot::Result<bool> {
        self.inner.redraw_icon().await
    }

    async fn reload_extension(&self, loaded: &PageRefresh) -> dev_hot::Result<()> {
        self.inner.reload_extension(loaded).await
    }

    async fn refresh_pages(&self, refresh: &PageRefresh) -> dev_hot::Result<usize> {
        self.inner.refresh_pages(refresh).await
    }

    async fn repaint_theme(&self, theme: &PageRefresh) -> dev_hot::Result<()> {
        self.inner.repaint_theme(theme).await?;
        if let Some(native) = &self.native {
            native.repaint();
        }
        Ok(())
    }
}
