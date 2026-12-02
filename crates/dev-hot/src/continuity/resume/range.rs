//! Reading the `Range` a request asks for, and the content its URL names.

const BYTES_UNIT: &str = "bytes=";

/// One byte range: `bytes=first-last`, or open ended without `last`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ByteRange {
    pub(super) first: usize,
    pub(super) last: Option<usize>,
}

impl ByteRange {
    /// A single range with a first byte; suffix and multiple ranges are left to the browser.
    pub(super) fn parse(header: &str) -> Option<Self> {
        let (first, last) = header.trim().strip_prefix(BYTES_UNIT)?.split_once('-')?;
        let first = first.parse().ok()?;
        if last.is_empty() {
            return Some(Self { first, last: None });
        }
        let last = last.parse().ok()?;
        (last >= first).then_some(Self {
            first,
            last: Some(last),
        })
    }

    /// The end (exclusive) of this range in a content of `total` bytes, when it starts inside it.
    pub(super) fn end_within(self, total: usize) -> Option<usize> {
        let end = self
            .last
            .map_or(total, |last| last.saturating_add(1).min(total));
        (self.first < total).then_some(end)
    }
}

/// What names the content behind `url`: its path and the `identity` parameters, whichever host and
/// signature serve it; the whole URL when it has none of them.
pub(super) fn content_key(url: &str, identity: &[String]) -> String {
    let Some((location, query)) = url.split_once('?') else {
        return url.to_owned();
    };
    let mut named: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let name = pair.split('=').next().unwrap_or_default();
            identity.iter().any(|wanted| wanted == name)
        })
        .collect();
    if named.is_empty() {
        return url.to_owned();
    }
    named.sort_unstable();
    let path = location
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'))
        .map_or(location, |(_, path)| path);
    format!("{path}?{}", named.join("&"))
}
