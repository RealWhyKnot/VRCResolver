use http::HeaderMap;
use http::header::{ACCEPT_ENCODING, CONTENT_LENGTH, HeaderName, HeaderValue};

const SKIPPED_REQUEST_HEADERS: [&str; 12] = [
    "host",
    "connection",
    "cookie",
    "authorization",
    "accept-encoding",
    "content-length",
    "content-type",
    "keep-alive",
    "proxy-connection",
    "te",
    "transfer-encoding",
    "upgrade",
];

const DROPPED_RESPONSE_HEADERS: [&str; 9] = [
    "transfer-encoding",
    "alt-svc",
    "server",
    "cf-cache-status",
    "speculation-rules",
    "report-to",
    "nel",
    "connection",
    "keep-alive",
];

pub fn should_drop_response_header(name: &str) -> bool {
    DROPPED_RESPONSE_HEADERS
        .iter()
        .any(|detail| detail.eq_ignore_ascii_case(name))
        || name
            .get(..3)
            .is_some_and(|part| part.eq_ignore_ascii_case("cf-"))
}

pub fn forward_request_headers(src: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in src {
        if SKIPPED_REQUEST_HEADERS.contains(&name.as_str()) {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    out.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    out
}

pub(super) fn retain_playback_headers(headers: &mut HeaderMap) {
    *headers = headers
        .iter()
        .filter(|(name, _)| {
            matches!(
                name.as_str(),
                "accept"
                    | "accept-encoding"
                    | "if-match"
                    | "if-modified-since"
                    | "if-none-match"
                    | "if-range"
                    | "if-unmodified-since"
                    | "range"
                    | "user-agent"
            )
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
}

pub struct CopiedHeaders {
    pub headers: HeaderMap,
    pub passed: usize,
    pub dropped: usize,
}

pub fn copy_response_headers(src: &HeaderMap, body_rewritten: bool) -> CopiedHeaders {
    let mut headers = HeaderMap::new();
    let mut passed = 0;
    let mut dropped = 0;
    for name in src.keys() {
        let key = name.as_str();
        if should_drop_response_header(key) {
            dropped += 1;
            continue;
        }
        if key == "content-length" || key == "content-type" {
            continue;
        }
        if body_rewritten
            && matches!(
                key,
                "accept-ranges"
                    | "content-digest"
                    | "content-encoding"
                    | "content-location"
                    | "content-md5"
                    | "content-range"
                    | "digest"
                    | "etag"
                    | "last-modified"
                    | "repr-digest"
            )
        {
            dropped += 1;
            continue;
        }
        if let Ok(header) = HeaderValue::from_bytes(&join_values(src, name)) {
            headers.insert(name.clone(), header);
            passed += 1;
        }
    }
    CopiedHeaders {
        headers,
        passed,
        dropped,
    }
}

fn join_values(src: &HeaderMap, name: &HeaderName) -> Vec<u8> {
    let mut out = Vec::new();
    for (index, header) in src.get_all(name).iter().enumerate() {
        if index > 0 {
            out.extend_from_slice(b", ");
        }
        out.extend_from_slice(header.as_bytes());
    }
    out
}

pub fn first_header(src: &HeaderMap, name: &str) -> Option<String> {
    src.get(name)
        .and_then(|header| header.to_str().ok())
        .map(str::to_owned)
}

pub fn long_header(src: &HeaderMap, name: &str) -> i64 {
    first_header(src, name)
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(-1)
}

pub fn content_length(src: &HeaderMap) -> Option<u64> {
    src.get(CONTENT_LENGTH)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}
