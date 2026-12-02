//! The server's own connection to a download's source. It asks for one bounded range after
//! another from the byte it holds, whether or not anyone is waiting, so a dropped connection or a
//! freshly signed URL goes on where the last one stopped.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::header::{HeaderMap, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::{Client, Response, StatusCode};
use tokio::sync::watch;
use tokio::time::sleep;

/// How much one upstream request asks for.
const CHUNK_BYTES: usize = 8 * 1024 * 1024;
/// The largest download held; a larger one is left to the browser.
pub(super) const MAX_DOWNLOAD_BYTES: usize = 512 * 1024 * 1024;
/// How many requests in a row may bring nothing before the download stops.
const MAX_ATTEMPTS: u32 = 4;
const RETRY_DELAY: Duration = Duration::from_millis(500);
const UNKNOWN_CONTENT_TYPE: &str = "application/octet-stream";

/// Where the bytes come from, replaced by every newer request for the same content.
#[derive(Debug, Clone)]
pub(super) struct Source {
    pub(super) url: String,
    pub(super) headers: HeaderMap,
}

/// What is held of a download.
#[derive(Debug, Default)]
pub(super) struct Buffer {
    pub(super) bytes: Vec<u8>,
    /// The content's length, once the source has told it.
    pub(super) total: Option<usize>,
    pub(super) content_type: String,
    /// No task is fetching: the content is complete, or the source gave up.
    pub(super) is_stopped: bool,
}

impl Buffer {
    pub(super) fn is_complete(&self) -> bool {
        self.total == Some(self.bytes.len())
    }
}

/// One download: its bytes so far and the source of the rest.
#[derive(Debug)]
pub(super) struct Download {
    pub(super) buffer: watch::Sender<Buffer>,
    pub(super) source: Mutex<Source>,
}

impl Download {
    fn source(&self) -> Source {
        self.source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("{0}")]
    Request(#[from] reqwest::Error),
    #[error("the source answered {0}")]
    Status(StatusCode),
    #[error("the source's Content-Range doesn't continue the bytes held")]
    Mismatch,
    #[error("the content is larger than {MAX_DOWNLOAD_BYTES} bytes")]
    TooLarge,
}

/// `bytes first-last/total`, as `(first, total)`.
fn content_range(response: &Response) -> Option<(usize, usize)> {
    let value = response.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    let (span, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (first, _) = span.split_once('-')?;
    Some((first.parse().ok()?, total.parse().ok()?))
}

/// Asks for the next range and appends it as it arrives, so a cut connection keeps what came.
async fn fetch_next(client: &Client, download: &Download) -> Result<(), Failure> {
    let held = download.buffer.borrow().bytes.len();
    let Source { url, headers } = download.source();
    let last = held.saturating_add(CHUNK_BYTES - 1);
    let mut response = client
        .get(url)
        .headers(headers)
        .header(RANGE, format!("bytes={held}-{last}"))
        .send()
        .await?;
    let is_partial = response.status() == StatusCode::PARTIAL_CONTENT;
    if !is_partial {
        return Err(Failure::Status(response.status()));
    }
    let (first, total) = content_range(&response).ok_or(Failure::Mismatch)?;
    let known = download.buffer.borrow().total;
    let is_other_content = first != held || known.is_some_and(|known| known != total);
    if is_other_content {
        return Err(Failure::Mismatch);
    }
    let is_too_large = total > MAX_DOWNLOAD_BYTES;
    if is_too_large {
        return Err(Failure::TooLarge);
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or(UNKNOWN_CONTENT_TYPE)
        .to_owned();
    download.buffer.send_modify(|buffer| {
        buffer.total = Some(total);
        buffer.content_type = content_type;
        buffer
            .bytes
            .reserve_exact(total.saturating_sub(buffer.bytes.len()));
    });
    while let Some(piece) = response.chunk().await? {
        let is_overrun = piece.len() > total.saturating_sub(download.buffer.borrow().bytes.len());
        if is_overrun {
            return Err(Failure::Mismatch);
        }
        download
            .buffer
            .send_modify(|buffer| buffer.bytes.extend_from_slice(&piece));
    }
    Ok(())
}

/// Fetches until the content is complete or the source gives up, then marks the download stopped.
pub(super) async fn run(client: Client, download: Arc<Download>) {
    let mut attempts = 0;
    while !download.buffer.borrow().is_complete() {
        let before = download.buffer.borrow().bytes.len();
        let outcome = fetch_next(&client, &download).await;
        let is_advanced = download.buffer.borrow().bytes.len() > before;
        if is_advanced {
            attempts = 0;
        } else {
            attempts += 1;
        }
        let Err(error) = outcome else {
            let has_attempts_left = attempts < MAX_ATTEMPTS;
            if has_attempts_left {
                continue;
            }
            break;
        };
        // A refusal doesn't change on a retry; only a newer request's URL can
        let is_final = !matches!(error, Failure::Request(_));
        tracing::warn!("resume: the upstream stopped at byte {before}: {error}");
        let is_given_up = is_final || attempts >= MAX_ATTEMPTS;
        if is_given_up {
            break;
        }
        sleep(RETRY_DELAY * attempts.max(1)).await;
    }
    download
        .buffer
        .send_modify(|buffer| buffer.is_stopped = true);
}
