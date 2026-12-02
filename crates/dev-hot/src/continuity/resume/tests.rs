use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::continuity::resume::range::{content_key, ByteRange};
use crate::continuity::resume::{Cache, Ranged, RestartSettings, ResumeSettings};

const CONTENT: &[u8] = b"0123456789abcdefghij";
/// How much of an answer the first connection sends before it is cut.
const CUT_AFTER: usize = 7;

/// Serves ranges of `CONTENT`, cutting the first connection mid-body, and notes each range asked.
async fn flaky_source() -> std::io::Result<(String, Arc<Mutex<Vec<String>>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/file", listener.local_addr()?);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let noted = Arc::clone(&asked);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0; 4096];
            let Ok(length) = stream.read(&mut request).await else {
                return;
            };
            let text = String::from_utf8_lossy(request.get(..length).unwrap_or_default());
            let range = text
                .lines()
                .find_map(|line| line.strip_prefix("range: "))
                .unwrap_or_default()
                .to_owned();
            let first = ByteRange::parse(&range).map_or(0, |range| range.first);
            let body = CONTENT.get(first..).unwrap_or_default();
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {first}-{}/{}\r\nConnection: close\r\n\r\n",
                body.len(),
                CONTENT.len() - 1,
                CONTENT.len()
            );
            let is_first = {
                let mut noted = noted.lock().unwrap_or_else(PoisonError::into_inner);
                noted.push(range);
                noted.len() == 1
            };
            let sent = if is_first {
                body.get(..CUT_AFTER).unwrap_or_default()
            } else {
                body
            };
            stream.write_all(head.as_bytes()).await.ok();
            stream.write_all(sent).await.ok();
        }
    });
    Ok((url, asked))
}

#[tokio::test]
async fn a_cut_download_goes_on_from_the_byte_held_and_serves_a_resigned_url() -> std::io::Result<()>
{
    let (url, asked) = flaky_source().await?;
    let cache = Cache::new(ResumeSettings {
        urls: vec!["*".to_owned()],
        identity: vec!["id".to_owned()],
        sabr: Vec::new(),
        restart: RestartSettings::OFF,
    });
    let first_url = format!("{url}?id=a&signature=1");
    let first = cache
        .answer(Ranged {
            url: &first_url,
            range: "bytes=2-11",
            headers: &[],
        })
        .await;
    assert_eq!(
        first.map(|answer| answer.bytes),
        Some(b"23456789ab".to_vec())
    );
    // A restarted extension signs a new URL and asks for the rest
    let second_url = format!("{url}?id=a&signature=2");
    let second = cache
        .answer(Ranged {
            url: &second_url,
            range: "bytes=12-",
            headers: &[],
        })
        .await;
    assert_eq!(
        second.map(|answer| (answer.bytes, answer.total, answer.held_before)),
        Some((b"cdefghij".to_vec(), CONTENT.len(), CONTENT.len()))
    );
    let asked = asked.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(asked.len(), 2);
    assert!(asked
        .last()
        .is_some_and(|range| range.starts_with(&format!("bytes={CUT_AFTER}-"))));
    Ok(())
}

#[test]
fn one_readable_range_is_taken_and_clamped_to_the_content() {
    let open = ByteRange::parse("bytes=5-");
    assert_eq!(open.and_then(|range| range.end_within(10)), Some(10));
    let long = ByteRange::parse("bytes=5-99");
    assert_eq!(long.and_then(|range| range.end_within(10)), Some(10));
    assert_eq!(long.and_then(|range| range.end_within(5)), None);
    assert_eq!(ByteRange::parse("bytes=-5"), None);
    assert_eq!(ByteRange::parse("bytes=0-1,3-4"), None);
    assert_eq!(ByteRange::parse("bytes=5-1"), None);
}

#[test]
fn content_is_named_by_its_path_and_identity_parameters() {
    let identity = ["itag".to_owned(), "id".to_owned()];
    let one = content_key("https://a.example/play?id=1&itag=18&sig=x", &identity);
    let other = content_key("https://b.example/play?sig=y&itag=18&id=1", &identity);
    assert_eq!(one, other);
    let unnamed = "https://a.example/play?sig=x";
    assert_eq!(content_key(unnamed, &identity), unnamed);
}
