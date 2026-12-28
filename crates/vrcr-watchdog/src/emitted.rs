use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use vrcr_shared::source_url;
use vrcr_shared::trust_gateway::{extract_target, session, session_id};
use vrcr_shared::wire::{MediaKind, Player};

use crate::clock::{self, Now};
use crate::resolve_cache::{CacheCandidate, ResolveCache};

pub const MAX_ENTRIES: usize = 256;
pub const MAX_IDS: usize = 256;
pub const ENTRY_TTL: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub source_url: String,
    pub correlation_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct ServedDelivery {
    pub(crate) source_url: String,
    pub(crate) resolved_url: String,
    pub(crate) correlation_id: Option<String>,
    pub(crate) candidate: Option<CacheCandidate>,
    pub(crate) media_kind: MediaKind,
}

impl ServedDelivery {
    pub(crate) fn origin(&self) -> Origin {
        Origin {
            source_url: self.source_url.clone(),
            correlation_id: self.correlation_id.clone(),
        }
    }

    pub(crate) fn evict(&self, cache: Option<&ResolveCache>) -> usize {
        cache
            .zip(self.candidate.as_ref())
            .map_or(0, |(cache, candidate)| {
                cache.evict_candidate(candidate, &self.resolved_url)
            })
    }
}

struct Entry {
    key: String,
    normalized: String,
    origin: Origin,
    media_kind: MediaKind,
    at: SystemTime,
}

struct IdEntry {
    request_id: String,
    origin: Origin,
    at: SystemTime,
}

struct SessionEntry {
    session: String,
    player: Player,
    delivery: ServedDelivery,
    at: SystemTime,
}

#[derive(Default)]
struct State {
    urls: VecDeque<Entry>,
    ids: VecDeque<IdEntry>,
    sessions: VecDeque<SessionEntry>,
}

pub struct EmittedUrls {
    now: Now,
    state: Mutex<State>,
}

impl Default for EmittedUrls {
    fn default() -> Self {
        EmittedUrls::new(clock::system())
    }
}

impl EmittedUrls {
    pub fn new(now: Now) -> EmittedUrls {
        EmittedUrls {
            now,
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn remember_delivery(&self, id: &str, player: Player, delivery: ServedDelivery) {
        let session = session_id(id);
        if session.is_empty() {
            return;
        }
        let now = (self.now)();
        let mut state = self.state();
        state.sessions.retain(|entry| {
            !expired(entry.at, now)
                && (entry.session != session
                    || entry.delivery.resolved_url != delivery.resolved_url)
        });
        state.sessions.push_back(SessionEntry {
            session,
            player,
            delivery,
            at: now,
        });
        while state.sessions.len() > MAX_IDS {
            state.sessions.pop_front();
        }
        drop(state);
    }

    pub(crate) fn delivery_by_url(&self, url: &str) -> Option<(Player, ServedDelivery)> {
        let session = session(url)?;
        let target = extract_target(url)?;
        let now = (self.now)();
        self.state()
            .sessions
            .iter()
            .rev()
            .find(|entry| {
                !expired(entry.at, now)
                    && entry.session == session
                    && entry.delivery.resolved_url == target
            })
            .map(|entry| (entry.player, entry.delivery.clone()))
    }

    pub fn remember(&self, emitted: &str, origin: &Origin) {
        self.remember_resolved(emitted, origin, MediaKind::Unknown);
    }

    pub fn remember_resolved(&self, emitted: &str, origin: &Origin, media_kind: MediaKind) {
        let key = emitted.trim();
        if key.is_empty() || origin.source_url.trim().is_empty() {
            return;
        }
        let now = (self.now)();
        let mut state = self.state();
        state
            .urls
            .retain(|entry| entry.key != key && !expired(entry.at, now));
        state.urls.push_back(Entry {
            key: key.to_owned(),
            normalized: source_url::normalize(key),
            origin: origin.clone(),
            media_kind,
            at: now,
        });
        while state.urls.len() > MAX_ENTRIES {
            state.urls.pop_front();
        }
        drop(state);
    }

    pub fn remember_id(&self, request_id: &str, origin: &Origin) {
        let request_id = request_id.trim();
        if request_id.is_empty() || origin.source_url.trim().is_empty() {
            return;
        }
        let now = (self.now)();
        let mut state = self.state();
        state
            .ids
            .retain(|id_entry| id_entry.request_id != request_id && !expired(id_entry.at, now));
        state.ids.push_back(IdEntry {
            request_id: request_id.to_owned(),
            origin: origin.clone(),
            at: now,
        });
        while state.ids.len() > MAX_IDS {
            state.ids.pop_front();
        }
        drop(state);
    }

    pub fn origin_by_id(&self, id: &str) -> Option<Origin> {
        let id = id.trim();
        if id.is_empty() {
            return None;
        }
        let now = (self.now)();
        let state = self.state();
        let live = || {
            state
                .ids
                .iter()
                .rev()
                .filter(|id_entry| !expired(id_entry.at, now))
        };
        live()
            .find(|id_entry| id_entry.request_id == id)
            .or_else(|| {
                live().find(|id_entry| id_entry.origin.correlation_id.as_deref() == Some(id))
            })
            .map(|id_entry| id_entry.origin.clone())
    }

    pub fn emitted_at(&self, id: &str) -> Option<SystemTime> {
        let id = id.trim();
        if id.is_empty() {
            return None;
        }
        let now = (self.now)();
        let state = self.state();
        let live = || {
            state
                .ids
                .iter()
                .rev()
                .filter(|id_entry| !expired(id_entry.at, now))
        };
        live()
            .find(|id_entry| id_entry.request_id == id)
            .or_else(|| {
                live().find(|id_entry| id_entry.origin.correlation_id.as_deref() == Some(id))
            })
            .map(|id_entry| id_entry.at)
    }

    pub fn origin_by_url(&self, emitted: &str) -> Option<Origin> {
        let now = (self.now)();
        let state = self.state();
        find_entry(&state, emitted, now).map(|entry| entry.origin.clone())
    }

    pub fn media_kind_by_url(&self, emitted: &str) -> MediaKind {
        if let Some((_, delivery)) = self.delivery_by_url(emitted) {
            return delivery.media_kind;
        }
        let now = (self.now)();
        let state = self.state();
        find_entry(&state, emitted, now).map_or(MediaKind::Unknown, |entry| entry.media_kind)
    }

    pub fn origin_for_revocation(
        &self,
        request_id: &str,
        correlation_id: Option<&str>,
        url: Option<&str>,
    ) -> Option<Origin> {
        self.origin_by_id(request_id)
            .or_else(|| correlation_id.and_then(|id| self.origin_by_id(id)))
            .or_else(|| url.and_then(|other_url| self.origin_by_url(other_url)))
            .or_else(|| {
                url.filter(|url| !url.trim().is_empty()).map(|url| Origin {
                    source_url: url.to_owned(),
                    correlation_id: correlation_id.map(str::to_owned),
                })
            })
    }

    pub fn len(&self) -> usize {
        self.state().urls.len()
    }

    pub fn id_count(&self) -> usize {
        self.state().ids.len()
    }

    pub fn is_empty(&self) -> bool {
        let state = self.state();
        state.urls.is_empty() && state.ids.is_empty()
    }
}

fn find_entry<'state>(
    state: &'state State,
    emitted: &str,
    now: SystemTime,
) -> Option<&'state Entry> {
    let key = emitted.trim();
    if key.is_empty() {
        return None;
    }
    let target = extract_target(key);
    let normalized = source_url::normalize(target.as_deref().unwrap_or(key));
    let live = || {
        state
            .urls
            .iter()
            .rev()
            .filter(|entry| !expired(entry.at, now))
    };
    live()
        .find(|entry| entry.key == key)
        .or_else(|| {
            target
                .as_deref()
                .and_then(|text| live().find(|entry| entry.key == text))
        })
        .or_else(|| live().find(|entry| entry.normalized == normalized))
}

fn expired(at: SystemTime, now: SystemTime) -> bool {
    now.duration_since(at).is_ok_and(|age| age > ENTRY_TTL)
}
