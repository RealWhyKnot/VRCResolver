use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use http::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use http::{HeaderMap, HeaderValue};

const CAPACITY: usize = 256;
const EXPIRY: Duration = Duration::from_secs(300);

#[derive(Clone)]
struct Media {
    target: String,
    request: HeaderMap,
    etag: Option<HeaderValue>,
    modified: Option<HeaderValue>,
    seen: Instant,
}

#[derive(Default)]
pub(super) struct MediaValidators {
    plays: Mutex<HashMap<String, VecDeque<Media>>>,
}

pub(super) fn variant(request: &HeaderMap) -> HeaderMap {
    let mut headers = request.clone();
    for name in [
        "range",
        "if-range",
        "if-none-match",
        "if-modified-since",
        "x-request-id",
    ] {
        headers.remove(name);
    }
    headers
}

impl MediaValidators {
    pub(super) fn observe(
        &self,
        playback: &str,
        target: &str,
        request: HeaderMap,
        headers: &HeaderMap,
        media: bool,
    ) {
        let etag = media.then(|| headers.get(ETAG).cloned()).flatten();
        let modified = media.then(|| headers.get(LAST_MODIFIED).cloned()).flatten();
        let store = etag.is_some() || modified.is_some();
        let now = Instant::now();
        let mut plays = self.plays.lock().unwrap_or_else(|error| error.into_inner());
        if !store && !plays.contains_key(playback) {
            drop(plays);
            return;
        }
        plays.retain(|_, entries| {
            entries.retain(|entry| now.saturating_duration_since(entry.seen) < EXPIRY);
            !entries.is_empty()
        });
        if !store {
            if let Some(entries) = plays.get_mut(playback) {
                entries.retain(|entry| entry.target != target || entry.request != request);
                if entries.is_empty() {
                    plays.remove(playback);
                }
            }
            drop(plays);
            return;
        }
        if plays.len() >= CAPACITY
            && !plays.contains_key(playback)
            && let Some(oldest) = plays
                .iter()
                .filter_map(|(key, entries)| entries.back().map(|entry| (key, entry.seen)))
                .min_by_key(|(_, seen)| *seen)
                .map(|(key, _)| key.clone())
        {
            plays.remove(&oldest);
        }
        let entries = plays.entry(playback.to_owned()).or_default();
        entries.retain(|entry| entry.target != target || entry.request != request);
        entries.push_back(Media {
            target: target.to_owned(),
            request,
            etag,
            modified,
            seen: now,
        });
        while entries.len() > CAPACITY {
            entries.pop_front();
        }
        drop(plays);
    }

    pub(super) fn unchanged(
        &self,
        playback: &str,
        target: &str,
        request: &HeaderMap,
        response: &HeaderMap,
    ) -> bool {
        let selected = variant(request);
        let media = self
            .plays
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(playback)
            .and_then(|entries| {
                entries
                    .iter()
                    .find(|entry| entry.target == target && entry.request == selected)
            })
            .cloned();
        let Some(media) = media else {
            return false;
        };
        if media.seen.elapsed() >= EXPIRY
            || response
                .get(ETAG)
                .is_some_and(|actual| media.etag.as_ref() != Some(actual))
        {
            return false;
        }
        if let Some(conditional) = request.get(IF_NONE_MATCH) {
            return media.etag.as_ref().is_some_and(|etag| {
                response
                    .get(ETAG)
                    .map_or(conditional == etag, |actual| actual == etag)
            });
        }
        media.modified.as_ref().is_some_and(|modified| {
            request.get(IF_MODIFIED_SINCE) == Some(modified)
                && response
                    .get(LAST_MODIFIED)
                    .is_none_or(|actual| actual == modified)
        })
    }
}
