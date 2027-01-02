use http::HeaderMap;
use http::header::{
    ACCEPT_ENCODING, CONNECTION, CONTENT_LENGTH, HeaderName, HeaderValue, SET_COOKIE,
};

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

fn connection_tokens(source: &HeaderMap) -> Vec<String> {
    source
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|text| text.split(','))
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

pub fn forward_request_headers(source: &HeaderMap) -> HeaderMap {
    let hop_by_hop = connection_tokens(source);
    let mut output = HeaderMap::with_capacity(source.len().saturating_add(1));
    for (name, value) in source {
        let key = name.as_str();
        if SKIPPED_REQUEST_HEADERS.contains(&key) || hop_by_hop.iter().any(|token| token == key) {
            continue;
        }
        output.append(name.clone(), value.clone());
    }
    output.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    output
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

pub fn copy_response_headers(source: &HeaderMap, body_rewritten: bool) -> CopiedHeaders {
    let hop_by_hop = connection_tokens(source);
    let mut headers = HeaderMap::with_capacity(source.len());
    let mut passed = 0;
    let mut dropped = 0;
    for name in source.keys() {
        let key = name.as_str();
        if should_drop_response_header(key) || hop_by_hop.iter().any(|token| token == key) {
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
        if name == SET_COOKIE {
            for value in source.get_all(name) {
                headers.append(name.clone(), value.clone());
                passed += 1;
            }
            continue;
        }
        let mut values = source.get_all(name).iter();
        let Some(first) = values.next() else {
            continue;
        };
        if values.next().is_none() {
            headers.insert(name.clone(), first.clone());
            passed += 1;
        } else if let Ok(header) = HeaderValue::from_bytes(&join_values(source, name)) {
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

fn join_values(source: &HeaderMap, name: &HeaderName) -> Vec<u8> {
    let mut output = Vec::new();
    for (index, header) in source.get_all(name).iter().enumerate() {
        if index > 0 {
            output.extend_from_slice(b", ");
        }
        output.extend_from_slice(header.as_bytes());
    }
    output
}

pub fn first_header(source: &HeaderMap, name: &str) -> Option<String> {
    source
        .get(name)
        .and_then(|header| header.to_str().ok())
        .map(str::to_owned)
}

pub fn long_header(source: &HeaderMap, name: &str) -> i64 {
    first_header(source, name)
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(-1)
}

pub fn content_length(source: &HeaderMap) -> Option<u64> {
    source
        .get(CONTENT_LENGTH)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}
