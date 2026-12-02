//! The downloads held, by the content they name, and the answers cut from them.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Client;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::continuity::resume::cors::cors_headers;
use crate::continuity::resume::range::{content_key, ByteRange};
use crate::continuity::resume::sabr::Segments;
use crate::continuity::resume::upstream::{self, Buffer, Download, Source, MAX_DOWNLOAD_BYTES};
use crate::continuity::resume::ResumeSettings;

/// The largest single answer; one `Fetch.fulfillRequest` carries a whole body.
const MAX_ANSWER_BYTES: usize = 64 * 1024 * 1024;
/// How long a request waits for its bytes before the browser is left to fetch them.
const ANSWER_WAIT: Duration = Duration::from_secs(60);
/// The oldest downloads are dropped once those held may exceed this together.
const MAX_HELD_BYTES: usize = 2 * MAX_DOWNLOAD_BYTES;
/// Headers the server's connection sets itself.
const OWN_HEADERS: [&str; 5] = [
    "accept-encoding",
    "connection",
    "content-length",
    "host",
    "range",
];

/// A ranged request the browser holds.
#[derive(Debug, Clone, Copy)]
pub struct Ranged<'request> {
    /// The URL asked for.
    pub url: &'request str,
    /// Its `Range` header.
    pub range: &'request str,
    /// All its headers, as the browser reports them.
    pub headers: &'request [(String, String)],
}

/// The bytes one request asked for.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    /// The range itself.
    pub bytes: Vec<u8>,
    /// Its first byte's place in the content.
    pub first: usize,
    /// The whole content's length.
    pub total: usize,
    /// The content type the source named.
    pub content_type: String,
    /// How many of the content's bytes were held before this request.
    pub held_before: usize,
}

impl Answer {
    /// The headers of the `206` carrying it, readable by the extension at `origin`.
    pub(crate) fn response_headers(&self, origin: &str) -> Vec<(&'static str, String)> {
        let last = self.first + self.bytes.len().saturating_sub(1);
        let mut headers = cors_headers(origin);
        headers.extend([
            ("Content-Type", self.content_type.clone()),
            ("Content-Length", self.bytes.len().to_string()),
            (
                "Content-Range",
                format!("bytes {}-{last}/{}", self.first, self.total),
            ),
            ("Accept-Ranges", "bytes".to_owned()),
            (
                "Access-Control-Expose-Headers",
                "Content-Length, Content-Range".to_owned(),
            ),
        ]);
        headers
    }
}

#[derive(Debug)]
struct Entry {
    key: String,
    download: Arc<Download>,
    task: JoinHandle<()>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Every download the server carries, oldest first.
#[derive(Debug)]
pub struct Cache {
    client: Client,
    settings: ResumeSettings,
    entries: Mutex<VecDeque<Entry>>,
    sabr: Segments,
}

fn copied(headers: &[(String, String)]) -> HeaderMap {
    headers
        .iter()
        .filter(|(name, _)| !OWN_HEADERS.iter().any(|own| name.eq_ignore_ascii_case(own)))
        .filter_map(|(name, value)| {
            let name = HeaderName::from_bytes(name.as_bytes()).ok()?;
            Some((name, HeaderValue::from_str(value).ok()?))
        })
        .collect()
}

/// Drops the oldest downloads until those left fit the cap; an unfinished length counts in full.
fn evict(entries: &mut VecDeque<Entry>) {
    let size = |entry: &Entry| {
        let buffer = entry.download.buffer.borrow();
        buffer.total.unwrap_or(buffer.bytes.len())
    };
    let mut held: usize = entries.iter().map(size).sum();
    loop {
        let is_over_cap = held > MAX_HELD_BYTES && entries.len() > 1;
        if !is_over_cap {
            break;
        }
        let Some(oldest) = entries.pop_front() else {
            return;
        };
        held = held.saturating_sub(size(&oldest));
    }
}

impl Cache {
    /// An empty cache carrying what `settings` names.
    pub fn new(settings: ResumeSettings) -> Self {
        Self {
            client: Client::new(),
            settings,
            entries: Mutex::default(),
            sabr: Segments::default(),
        }
    }

    /// The `Fetch` URL patterns of the SABR requests whose segments are kept.
    pub fn sabr_patterns(&self) -> &[String] {
        &self.settings.sabr
    }

    /// The SABR segments kept.
    pub fn sabr(&self) -> &Segments {
        &self.sabr
    }

    /// The `Fetch` URL patterns of the downloads carried.
    pub fn url_patterns(&self) -> &[String] {
        &self.settings.urls
    }

    /// The download `request` names, fetching from its URL from now on, and the bytes it held.
    fn download(&self, request: Ranged<'_>) -> (Arc<Download>, usize) {
        let key = content_key(request.url, &self.settings.identity);
        let source = Source {
            url: request.url.to_owned(),
            headers: copied(request.headers),
        };
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let found = entries.iter_mut().find(|entry| entry.key == key);
        if let Some(entry) = found {
            let download = Arc::clone(&entry.download);
            *download
                .source
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = source;
            let (held, is_resumable) = {
                let buffer = download.buffer.borrow();
                let is_resumable = buffer.is_stopped && !buffer.is_complete();
                (buffer.bytes.len(), is_resumable)
            };
            if is_resumable {
                download
                    .buffer
                    .send_modify(|buffer| buffer.is_stopped = false);
                entry.task =
                    tokio::spawn(upstream::run(self.client.clone(), Arc::clone(&download)));
            }
            return (download, held);
        }
        let download = Arc::new(Download {
            buffer: watch::Sender::new(Buffer::default()),
            source: Mutex::new(source),
        });
        let task = tokio::spawn(upstream::run(self.client.clone(), Arc::clone(&download)));
        entries.push_back(Entry {
            key,
            download: Arc::clone(&download),
            task,
        });
        evict(&mut entries);
        (download, 0)
    }

    /// The bytes `request` asked for, once they are held; none when the browser should fetch them
    /// itself (an unreadable or too large range, or a source that gave up or stalled).
    pub async fn answer(&self, request: Ranged<'_>) -> Option<Answer> {
        let range = ByteRange::parse(request.range)?;
        let (download, held_before) = self.download(request);
        let mut receiver = download.buffer.subscribe();
        let is_settled = |buffer: &Buffer| {
            let is_held = buffer
                .total
                .and_then(|total| range.end_within(total))
                .is_some_and(|end| end <= buffer.bytes.len());
            is_held || buffer.is_stopped || !is_answerable(range, buffer.total)
        };
        let buffer = timeout(ANSWER_WAIT, receiver.wait_for(is_settled))
            .await
            .ok()?
            .ok()?;
        if !is_answerable(range, buffer.total) {
            return None;
        }
        let total = buffer.total?;
        let end = range.end_within(total)?;
        Some(Answer {
            bytes: buffer.bytes.get(range.first..end)?.to_vec(),
            first: range.first,
            total,
            content_type: buffer.content_type.clone(),
            held_before,
        })
    }
}

/// Whether one answer can carry `range` of a content this long; unknown lengths may still.
fn is_answerable(range: ByteRange, total: Option<usize>) -> bool {
    let Some(total) = total else {
        return true;
    };
    range
        .end_within(total)
        .is_some_and(|end| end.saturating_sub(range.first) <= MAX_ANSWER_BYTES)
}
