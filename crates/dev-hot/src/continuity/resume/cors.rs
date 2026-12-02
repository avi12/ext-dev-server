//! The headers of the answers the server gives held requests itself.

/// The headers letting `origin` read an answer, credentials included, and keeping it uncached.
pub(crate) fn cors_headers(origin: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Access-Control-Allow-Origin", origin.to_owned()),
        ("Access-Control-Allow-Credentials", "true".to_owned()),
        ("Cache-Control", "no-store".to_owned()),
    ]
}
