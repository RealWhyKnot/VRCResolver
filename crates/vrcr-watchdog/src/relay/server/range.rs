use super::*;
use crate::relay::upstream;
use http::header::{CONTENT_ENCODING, CONTENT_RANGE};

struct ByteRange {
    start: u64,
    length: u64,
    total: Option<u64>,
}

fn byte_range(headers: &http::HeaderMap) -> Option<ByteRange> {
    let mut values = headers.get_all(CONTENT_RANGE).iter();
    let (unit, value) = values.next()?.to_str().ok()?.split_once(' ')?;
    if values.next().is_some() || !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (bounds, total) = value.split_once('/')?;
    let (start, end) = bounds.split_once('-')?;
    let start = decimal(start)?;
    let end = decimal(end)?;
    let length = end.checked_sub(start)?.checked_add(1)?;
    let total = if total == "*" {
        None
    } else {
        let total = decimal(total)?;
        if end >= total {
            return None;
        }
        Some(total)
    };
    Some(ByteRange {
        start,
        length,
        total,
    })
}

fn decimal(value: &str) -> Option<u64> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

pub(super) fn body_length(headers: &http::HeaderMap) -> Option<u64> {
    Some(byte_range(headers)?.length)
}

pub(super) fn complete_length(headers: &http::HeaderMap) -> Option<u64> {
    let range = byte_range(headers)?;
    (range.start == 0
        && range.total == Some(range.length)
        && headers
            .get_all(CONTENT_ENCODING)
            .iter()
            .all(|encoding| encoding.as_bytes().eq_ignore_ascii_case(b"identity"))
        && content_length(headers).is_none_or(|length| length == range.length))
    .then_some(range.length)
}

pub(super) async fn prepare_manifest(
    response: &mut UpstreamResponse,
    length: u64,
    timeout: Duration,
) -> bool {
    let mut body = std::mem::replace(&mut response.body, upstream::empty_body());
    let deadline = tokio::time::Instant::now() + timeout;
    let mut consumed = Vec::new();
    let mut prefix = Vec::with_capacity(11);
    let is_hls = loop {
        match tokio::time::timeout_at(deadline, body.next()).await {
            Ok(Some(Ok(chunk))) => {
                if chunk.is_empty() {
                    continue;
                }
                let available = prefix.capacity() - prefix.len();
                prefix.extend_from_slice(&chunk[..available.min(chunk.len())]);
                consumed.push(Ok(chunk));
                if let Some(is_hls) = hls_header(&prefix) {
                    break is_hls;
                }
            }
            Ok(Some(Err(error))) => {
                consumed.push(Err(error));
                break false;
            }
            Ok(None) | Err(_) => break false,
        }
    };
    let replay = futures_util::stream::iter(consumed).chain(body);
    response.body = if is_hls {
        Box::pin(futures_util::stream::try_unfold(
            (replay, length),
            |(mut body, remaining)| async move {
                match body.next().await {
                    Some(chunk) => {
                        let chunk = chunk?;
                        let remaining = remaining
                            .checked_sub(
                                u64::try_from(chunk.len()).expect("length fits range counter"),
                            )
                            .ok_or_else(|| {
                                io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    "range exceeds declared length",
                                )
                            })?;
                        Ok(Some((chunk, (body, remaining))))
                    }
                    None if remaining == 0 => Ok(None),
                    None => Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "range ended before declared length",
                    )),
                }
            },
        ))
    } else {
        Box::pin(replay)
    };
    is_hls
}

fn hls_header(prefix: &[u8]) -> Option<bool> {
    let text = prefix.strip_prefix(b"\xef\xbb\xbf").unwrap_or(prefix);
    if prefix.len() < 3 && b"\xef\xbb\xbf".starts_with(prefix) {
        return None;
    }
    match text.split_first_chunk::<7>() {
        Some((b"#EXTM3U", rest)) => rest.first().map(|byte| matches!(byte, b'\r' | b'\n')),
        Some(_) => Some(false),
        None if b"#EXTM3U".starts_with(text) => None,
        None => Some(false),
    }
}
