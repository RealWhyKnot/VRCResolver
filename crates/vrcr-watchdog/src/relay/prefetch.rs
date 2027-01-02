use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use http::header::{ACCEPT, CONTENT_LENGTH, HeaderMap, HeaderValue, RANGE};
use http::{Method, StatusCode};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use url::Url;
use vrcr_shared::first_party::FirstPartyPolicy;

use super::security;
use super::upstream::{Upstream, UpstreamRequest, UpstreamResponse};

const MAX_ENTRIES: usize = 8;
const ENTRY_TTL: Duration = Duration::from_secs(15);
const MAX_BODY_BYTES: usize = 6 * 1024 * 1024;
const PREFETCH_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone)]
pub(crate) struct Prefetched {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub final_url: Option<Url>,
    pub body: Bytes,
}

impl Prefetched {
    pub(crate) fn into_response(self) -> UpstreamResponse {
        let body = self.body;
        UpstreamResponse {
            direct: true,
            final_url: self.final_url,
            status: self.status,
            headers: self.headers,
            body: Box::pin(futures_util::stream::once(async move {
                Ok::<Bytes, io::Error>(body)
            })),
        }
    }
}

enum Slot {
    InFlight(watch::Receiver<Option<Option<Arc<Prefetched>>>>),
    Ready {
        entry: Arc<Prefetched>,
        expires_at: Instant,
    },
}

#[derive(Default)]
pub(crate) struct StartupPrefetch {
    entries: Mutex<HashMap<String, Slot>>,
}

struct InFlightGuard<'cache> {
    entries: &'cache Mutex<HashMap<String, Slot>>,
    url: String,
    sender: watch::Sender<Option<Option<Arc<Prefetched>>>>,
    completed: bool,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(map.get(&self.url), Some(Slot::InFlight(_))) {
                map.remove(&self.url);
            }
            drop(map);
            let _ = self.sender.send(Some(None));
        }
    }
}

impl StartupPrefetch {
    pub(crate) fn warm(
        self: &Arc<Self>,
        upstream: Arc<dyn Upstream>,
        policy: Arc<RwLock<FirstPartyPolicy>>,
        url: String,
        shutdown: CancellationToken,
        tasks: &TaskTracker,
    ) {
        if url.is_empty() || shutdown.is_cancelled() {
            return;
        }
        let cache = Arc::clone(self);
        tasks.spawn(async move {
            let Some(first) = cache
                .fetch_and_store(&upstream, &policy, &url, &shutdown)
                .await
            else {
                return;
            };
            let base = first.final_url.as_ref().map_or(url.as_str(), Url::as_str);
            let Ok(text) = std::str::from_utf8(&first.body) else {
                return;
            };
            if !text.trim_start_matches('\u{feff}').starts_with("#EXTM3U") {
                return;
            }
            if text.contains("#EXT-X-STREAM-INF") {
                if let Some(child_url) = first_playlist_uri(text, base)
                    && let Some(media) = cache
                        .fetch_and_store(&upstream, &policy, &child_url, &shutdown)
                        .await
                {
                    let media_base = media
                        .final_url
                        .as_ref()
                        .map_or(child_url.as_str(), Url::as_str);
                    if let Ok(media_text) = std::str::from_utf8(&media.body) {
                        cache
                            .warm_media_segments(
                                &upstream, &policy, media_text, media_base, &shutdown,
                            )
                            .await;
                    }
                }
            } else {
                cache
                    .warm_media_segments(&upstream, &policy, text, base, &shutdown)
                    .await;
            }
        });
    }

    async fn warm_media_segments(
        &self,
        upstream: &Arc<dyn Upstream>,
        policy: &Arc<RwLock<FirstPartyPolicy>>,
        playlist: &str,
        base: &str,
        shutdown: &CancellationToken,
    ) {
        if let Some(initialization_url) = extract_initialization_map_uri(playlist, base) {
            let _ = self
                .fetch_and_store(upstream, policy, &initialization_url, shutdown)
                .await;
        }
        let is_vod = playlist.contains("#EXT-X-ENDLIST");
        let target = if is_vod {
            first_playlist_uri(playlist, base)
        } else {
            last_playlist_uri(playlist, base)
        };
        if let Some(segment_url) = target {
            let _ = self
                .fetch_and_store(upstream, policy, &segment_url, shutdown)
                .await;
        }
    }

    async fn fetch_and_store(
        &self,
        upstream: &Arc<dyn Upstream>,
        policy: &Arc<RwLock<FirstPartyPolicy>>,
        url: &str,
        shutdown: &CancellationToken,
    ) -> Option<Arc<Prefetched>> {
        if shutdown.is_cancelled() {
            return None;
        }
        let parsed = {
            let guard = policy
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            security::check_target_url(&guard, url).ok()?
        };
        let sender = {
            let now = Instant::now();
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            evict_expired(&mut map, now);
            if let Some(Slot::Ready { entry, .. }) = map.get(url) {
                return Some(Arc::clone(entry));
            }
            if map.contains_key(url) {
                return None;
            }
            if map.len() >= MAX_ENTRIES {
                evict_one(&mut map);
            }
            if map.len() >= MAX_ENTRIES {
                return None;
            }
            let (sender, receiver) = watch::channel(None);
            map.insert(url.to_owned(), Slot::InFlight(receiver));
            sender
        };
        let mut guard = InFlightGuard {
            entries: &self.entries,
            url: url.to_owned(),
            sender,
            completed: false,
        };

        let fetched = tokio::select! {
            () = shutdown.cancelled() => None,
            outcome = tokio::time::timeout(PREFETCH_TIMEOUT, fetch_bounded(upstream, parsed)) => {
                outcome.ok().flatten()
            }
        };
        let entry = fetched.map(Arc::new);
        {
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(ready) = &entry {
                map.insert(
                    url.to_owned(),
                    Slot::Ready {
                        entry: Arc::clone(ready),
                        expires_at: Instant::now() + ENTRY_TTL,
                    },
                );
            } else {
                map.remove(url);
            }
        }
        guard.completed = true;
        let _ = guard.sender.send(Some(entry.clone()));
        entry
    }

    pub(crate) async fn take_or_wait(
        &self,
        url: &str,
        request_headers: &HeaderMap,
        deadline: tokio::time::Instant,
        shutdown: &CancellationToken,
    ) -> Option<Prefetched> {
        if request_headers.contains_key(RANGE) {
            return None;
        }
        let receiver = {
            let now = Instant::now();
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            evict_expired(&mut map, now);
            let outcome = match map.remove(url) {
                Some(Slot::Ready { entry, .. }) => Ok((*entry).clone()),
                Some(Slot::InFlight(receiver)) => {
                    map.insert(url.to_owned(), Slot::InFlight(receiver.clone()));
                    Err(Some(receiver))
                }
                None => Err(None),
            };
            drop(map);
            match outcome {
                Ok(entry) => return Some(entry),
                Err(receiver) => receiver,
            }
        };
        let mut receiver = receiver?;
        let entry = {
            let waited = tokio::select! {
                () = shutdown.cancelled() => return None,
                result = tokio::time::timeout_at(deadline, receiver.wait_for(Option::is_some)) => {
                    result.ok().and_then(Result::ok)
                }
            };
            waited.and_then(|guard| guard.as_ref().and_then(Clone::clone))?
        };
        {
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(map.get(url), Some(Slot::Ready { .. })) {
                map.remove(url);
            }
            drop(map);
        }
        Some((*entry).clone())
    }
}

async fn fetch_bounded(upstream: &Arc<dyn Upstream>, url: Url) -> Option<Prefetched> {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    let response = upstream
        .send(UpstreamRequest {
            method: Method::GET,
            url,
            headers,
        })
        .await
        .ok()?;
    if !response.status.is_success() {
        return None;
    }
    if response
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<usize>().ok())
        .is_some_and(|len| len > MAX_BODY_BYTES)
    {
        return None;
    }
    let mut body = BytesMut::new();
    let mut stream = response.body;
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.ok()?;
        if body.len().saturating_add(bytes.len()) > MAX_BODY_BYTES {
            return None;
        }
        body.extend_from_slice(&bytes);
    }
    Some(Prefetched {
        status: response.status,
        headers: response.headers,
        final_url: response.final_url,
        body: body.freeze(),
    })
}

fn evict_expired(map: &mut HashMap<String, Slot>, now: Instant) {
    map.retain(|_, slot| match slot {
        Slot::InFlight(_) => true,
        Slot::Ready { expires_at, .. } => *expires_at > now,
    });
}

fn evict_one(map: &mut HashMap<String, Slot>) {
    let oldest = map
        .iter()
        .filter_map(|(key, slot)| match slot {
            Slot::Ready { expires_at, .. } => Some((key.clone(), *expires_at)),
            Slot::InFlight(_) => None,
        })
        .min_by_key(|(_, expires_at)| *expires_at)
        .map(|(key, _)| key);
    if let Some(key) = oldest {
        map.remove(&key);
    }
}

fn first_playlist_uri(playlist: &str, base: &str) -> Option<String> {
    let parsed_base = Url::parse(base).ok();
    playlist
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .and_then(|uri| resolve_uri(parsed_base.as_ref(), uri))
}

fn last_playlist_uri(playlist: &str, base: &str) -> Option<String> {
    let parsed_base = Url::parse(base).ok();
    playlist
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .and_then(|uri| resolve_uri(parsed_base.as_ref(), uri))
}

fn extract_initialization_map_uri(playlist: &str, base: &str) -> Option<String> {
    let parsed_base = Url::parse(base).ok();
    for line in playlist.lines().map(str::trim) {
        let Some(rest) = line.strip_prefix("#EXT-X-MAP:") else {
            continue;
        };
        let Some(start) = rest.find("URI=\"") else {
            continue;
        };
        let after = &rest[start + 5..];
        let Some(end) = after.find('"') else {
            continue;
        };
        let uri = &after[..end];
        if !uri.is_empty() {
            return resolve_uri(parsed_base.as_ref(), uri);
        }
    }
    None
}

fn resolve_uri(base: Option<&Url>, uri: &str) -> Option<String> {
    if let Ok(abs) = Url::parse(uri) {
        return Some(abs.into());
    }
    base?.join(uri).ok().map(Into::into)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::relay::upstream::{Sending, UpstreamError};

    struct MockUpstream {
        responses: HashMap<String, (StatusCode, Bytes)>,
        hits: Mutex<HashMap<String, usize>>,
        delay: Duration,
    }

    impl Upstream for MockUpstream {
        fn send(&self, request: UpstreamRequest) -> Sending<'_> {
            let key = request.url.to_string();
            *self
                .hits
                .lock()
                .expect("lock hits")
                .entry(key.clone())
                .or_insert(0) += 1;
            let entry = self.responses.get(&key).cloned();
            let delay = self.delay;
            Box::pin(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let Some((status, body)) = entry else {
                    return Err(UpstreamError::new("not_found", "missing fixture"));
                };
                Ok(UpstreamResponse {
                    direct: true,
                    final_url: Some(request.url),
                    status,
                    headers: HeaderMap::new(),
                    body: Box::pin(futures_util::stream::once(async move { Ok(body) })),
                })
            })
        }
    }

    #[tokio::test]
    async fn warms_master_media_and_first_segment_and_serves_from_memory() {
        let master = "https://proxy.vrcresolver.com/api/proxy/manifest.m3u8?q=abc";
        let media = "https://proxy.vrcresolver.com/api/proxy/seg.m3u8?url=child";
        let seg0 = "https://proxy.vrcresolver.com/api/proxy/seg.ts?url=s0";
        let mut responses = HashMap::new();
        responses.insert(
            master.to_owned(),
            (
                StatusCode::OK,
                Bytes::from(format!(
                    "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000\n{media}\n"
                )),
            ),
        );
        responses.insert(
            media.to_owned(),
            (
                StatusCode::OK,
                Bytes::from(format!("#EXTM3U\n#EXTINF:4.0,\n{seg0}\n#EXT-X-ENDLIST\n")),
            ),
        );
        responses.insert(
            seg0.to_owned(),
            (StatusCode::OK, Bytes::from_static(b"TSDATA0")),
        );

        let upstream = Arc::new(MockUpstream {
            responses,
            hits: Mutex::new(HashMap::new()),
            delay: Duration::ZERO,
        });
        let cache = Arc::new(StartupPrefetch::default());
        let shutdown = CancellationToken::new();
        let tasks = TaskTracker::new();

        let cloned = Arc::clone(&upstream);
        let upstream_dyn: Arc<dyn Upstream> = cloned;
        let policy = Arc::new(RwLock::new(FirstPartyPolicy::default()));
        cache.warm(
            upstream_dyn,
            policy,
            master.to_owned(),
            shutdown.clone(),
            &tasks,
        );
        tasks.close();
        tasks.wait().await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let empty = HeaderMap::new();
        assert!(
            cache
                .take_or_wait(master, &empty, deadline, &shutdown)
                .await
                .is_some()
        );
        assert!(
            cache
                .take_or_wait(media, &empty, deadline, &shutdown)
                .await
                .is_some()
        );
        let got_seg0 = cache
            .take_or_wait(seg0, &empty, deadline, &shutdown)
            .await
            .expect("seg0 prefetched");
        assert_eq!(got_seg0.body, Bytes::from_static(b"TSDATA0"));
        assert!(
            cache
                .take_or_wait(seg0, &empty, deadline, &shutdown)
                .await
                .is_none()
        );

        let hits = upstream.hits.lock().expect("lock hits");
        assert_eq!(hits.get(master), Some(&1));
        assert_eq!(hits.get(media), Some(&1));
        assert_eq!(hits.get(seg0), Some(&1));
    }

    #[tokio::test]
    async fn joins_in_flight_prefetch_and_skips_ranged_requests() {
        let segment_url = "https://proxy.vrcresolver.com/api/proxy/seg.ts?url=slow";
        let mut responses = HashMap::new();
        responses.insert(
            segment_url.to_owned(),
            (StatusCode::OK, Bytes::from_static(b"FAST")),
        );
        let upstream = Arc::new(MockUpstream {
            responses,
            hits: Mutex::new(HashMap::new()),
            delay: Duration::from_millis(25),
        });
        let cache = Arc::new(StartupPrefetch::default());
        let shutdown = CancellationToken::new();
        let tasks = TaskTracker::new();
        let counter = AtomicUsize::new(0);

        let cloned = Arc::clone(&upstream);
        let upstream_dyn: Arc<dyn Upstream> = cloned;
        let policy = Arc::new(RwLock::new(FirstPartyPolicy::default()));
        cache.warm(
            upstream_dyn,
            policy,
            segment_url.to_owned(),
            shutdown.clone(),
            &tasks,
        );
        tokio::task::yield_now().await;

        let mut ranged = HeaderMap::new();
        ranged.insert(RANGE, HeaderValue::from_static("bytes=0-10"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        assert!(
            cache
                .take_or_wait(segment_url, &ranged, deadline, &shutdown)
                .await
                .is_none()
        );

        let joined = cache
            .take_or_wait(segment_url, &HeaderMap::new(), deadline, &shutdown)
            .await
            .expect("joined in-flight prefetch");
        if joined.body == Bytes::from_static(b"FAST") {
            counter.fetch_add(1, Ordering::Relaxed);
        }
        assert_eq!(counter.load(Ordering::Relaxed), 1);
        tasks.close();
        tasks.wait().await;
    }
}
