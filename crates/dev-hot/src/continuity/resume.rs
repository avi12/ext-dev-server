//! `[resume]`: ranged downloads whose upstream connection the dev server owns, so their bytes
//! outlive the extension that asked for them. A reloaded extension asking again is answered from
//! the buffer, and the upstream goes on from the byte it reached. SABR segments (`sabr`) are kept
//! from the responses the browser fetched.

mod cache;
pub(crate) mod cors;
mod range;
mod restart;
pub mod sabr;
mod upstream;

#[cfg(test)]
mod tests;

pub use self::cache::{Answer, Cache, Ranged};
pub use self::restart::{ProgressField, RestartSettings};

/// Which downloads the dev server carries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResumeSettings {
    /// `Fetch` URL patterns (`*` and `?` wildcards) of the ranged downloads; none turns this off.
    pub urls: Vec<String>,
    /// The query parameters that name a download's content, so a freshly signed URL finds the
    /// bytes already held; without any, the whole URL names it.
    pub identity: Vec<String>,
    /// `Fetch` URL patterns of the SABR requests whose media segments are kept; none turns this
    /// off.
    pub sabr: Vec<String>,
    /// The jobs started again after an extension reload.
    pub restart: RestartSettings,
}

impl ResumeSettings {
    /// Whether any download is carried.
    pub fn is_carrying(&self) -> bool {
        !self.urls.is_empty() || !self.sabr.is_empty()
    }

    /// Whether anything at all is resumed.
    pub fn is_enabled(&self) -> bool {
        self.is_carrying() || self.restart.is_enabled()
    }
}
