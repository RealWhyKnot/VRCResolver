use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use vrcr_shared::source_url;

use crate::clock::{self, Now};
use crate::emitted::ServedDelivery;

pub const LEASES: [Duration; 3] = [
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(30 * 60),
];
pub const STRIKE_DEBOUNCE: Duration = Duration::from_secs(60);
pub const STRIKE_MEMORY: Duration = Duration::from_secs(2 * 60 * 60);
pub const OG_BLOCKED_TTL: Duration = Duration::from_secs(30 * 60);
pub const UNITY_ROUTE_TTL: Duration = Duration::from_secs(30 * 60);
pub const MAX_ENTRIES: usize = 512;

pub struct OgFallbackHint {
    now: Now,
    state: Mutex<State>,
}

#[derive(Clone, Copy)]
struct Entry {
    until: SystemTime,
    strikes: usize,
    last_strike: SystemTime,
}

struct UnityRoute {
    until: SystemTime,
    rejected: bool,
    served: Option<ServedDelivery>,
    served_session: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    TryUnity,
    Native(Option<Duration>),
}

#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    blocked_until: HashMap<String, SystemTime>,
    unity: HashMap<String, UnityRoute>,
}

impl Default for OgFallbackHint {
    fn default() -> Self {
        OgFallbackHint::new(clock::system())
    }
}

pub fn lease_for(strikes: usize) -> Duration {
    LEASES[strikes.clamp(1, LEASES.len()) - 1]
}

fn key(source_url: &str) -> Option<String> {
    let trimmed = source_url.trim();
    (!trimmed.is_empty()).then(|| source_url::normalize(trimmed))
}

impl OgFallbackHint {
    pub fn new(now: Now) -> OgFallbackHint {
        OgFallbackHint {
            now,
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn record_load_failure(&self, source_url: &str) -> Option<Duration> {
        let key = key(source_url)?;
        let now = (self.now)();
        let mut st = self.state();
        let lease = st.record_strike(key, now);
        drop(st);
        Some(lease)
    }

    pub fn should_prefer_og(&self, source_url: &str) -> bool {
        !self.is_og_blocked(source_url) && self.remaining(source_url).is_some()
    }

    pub fn remaining(&self, source_url: &str) -> Option<Duration> {
        let key = key(source_url)?;
        let now = (self.now)();
        let until = self.state().entries.get(&key)?.until;
        until.duration_since(now).ok().filter(|d| !d.is_zero())
    }

    pub fn strikes(&self, source_url: &str) -> usize {
        key(source_url)
            .and_then(|k| self.state().entries.get(&k).map(|e| e.strikes))
            .unwrap_or(0)
    }

    pub fn try_clear(&self, source_url: &str) -> bool {
        let Some(key) = key(source_url) else {
            return false;
        };
        let now = (self.now)();
        let mut st = self.state();
        st.blocked_until.remove(&key);
        st.entries.remove(&key).is_some_and(|e| e.until > now)
    }

    pub fn record_og_blocked(&self, source_url: &str) -> bool {
        let Some(key) = key(source_url).filter(|k| has_host(k)) else {
            return false;
        };
        let was_blocked = self.is_og_blocked(source_url);
        let now = (self.now)();
        let mut st = self.state();
        st.blocked_until.insert(key, now + OG_BLOCKED_TTL);
        prune(&mut st, now);
        drop(st);
        !was_blocked
    }

    pub fn is_og_blocked(&self, source_url: &str) -> bool {
        let Some(key) = key(source_url) else {
            return false;
        };
        let now = (self.now)();
        let mut st = self.state();
        match st.blocked_until.get(&key) {
            None => false,
            Some(until) if *until > now => true,
            Some(_) => {
                st.blocked_until.remove(&key);
                false
            }
        }
    }

    pub fn record_non_avpro_rejection(&self, source_url: &str) -> Rejection {
        self.record_player_rejection(source_url, Some(source_url))
            .map_or(Rejection::TryUnity, |(next, _)| next)
    }

    pub(crate) fn record_current_unity_rejection(
        &self,
        observed_url: &str,
        is_recent: impl FnOnce(&str) -> bool,
    ) -> Option<(Rejection, ServedDelivery)> {
        let session = vrcr_shared::trust_gateway::session(observed_url)?;
        let resolved = vrcr_shared::trust_gateway::extract_target(observed_url)?;
        let now = (self.now)();
        let mut st = self.state();
        let (key, route) = st.unity.iter_mut().find(|(_, route)| {
            route.until > now
                && route.served_session.as_deref() == Some(&session)
                && route
                    .served
                    .as_ref()
                    .is_some_and(|served| served.resolved_url == resolved)
        })?;
        if !is_recent(&route.served.as_ref()?.source_url) {
            return None;
        }
        let key = key.clone();
        let served = route.served.take()?;
        let lease = st.record_strike(key, now);
        drop(st);
        Some((Rejection::Native(Some(lease)), served))
    }

    pub(crate) fn record_player_rejection(
        &self,
        source_url: &str,
        observed_url: Option<&str>,
    ) -> Option<(Rejection, Option<ServedDelivery>)> {
        let Some(key) = key(source_url) else {
            return Some((Rejection::Native(None), None));
        };
        let now = (self.now)();
        let session = observed_url.and_then(vrcr_shared::trust_gateway::session);
        let mut st = self.state();
        let route = st.unity.entry(key.clone()).or_insert(UnityRoute {
            until: now + UNITY_ROUTE_TTL,
            rejected: true,
            served: None,
            served_session: None,
        });
        if route.served_session.is_some() && session.is_some() {
            return None;
        }
        if route.until <= now {
            *route = UnityRoute {
                until: now + UNITY_ROUTE_TTL,
                rejected: true,
                served: None,
                served_session: None,
            };
        }
        if let (Some(observed), Some(served)) = (observed_url, route.served.as_ref()) {
            let canonical = vrcr_shared::trust_gateway::extract_target(observed);
            let observed = canonical.as_deref().unwrap_or(observed);
            if observed != served.resolved_url && !source_url::same_source(observed, source_url) {
                return None;
            }
            let served = route.served.take();
            let lease = st.record_strike(key, now);
            drop(st);
            return Some((Rejection::Native(Some(lease)), served));
        }
        route.rejected = true;
        prune(&mut st, now);
        drop(st);
        Some((Rejection::TryUnity, None))
    }

    pub fn prefers_unity(&self, source_url: &str) -> bool {
        let Some(key) = key(source_url) else {
            return false;
        };
        let now = (self.now)();
        self.state()
            .unity
            .get(&key)
            .is_some_and(|route| route.until > now && route.rejected)
    }

    pub fn unity_served(&self, source_url: &str, resolved_url: &str) {
        self.unity_served_for_request(
            ServedDelivery {
                source_url: source_url.to_owned(),
                resolved_url: resolved_url.to_owned(),
                correlation_id: None,
                candidate: None,
            },
            None,
        );
    }

    pub(crate) fn unity_served_for_request(
        &self,
        delivery: ServedDelivery,
        request_id: Option<&str>,
    ) {
        let Some(key) = key(&delivery.source_url) else {
            return;
        };
        let now = (self.now)();
        let mut st = self.state();
        let route = st.unity.entry(key).or_insert(UnityRoute {
            until: now,
            rejected: false,
            served: None,
            served_session: None,
        });
        if route.until <= now {
            route.rejected = false;
        }
        route.served = Some(delivery);
        route.served_session = request_id.map(vrcr_shared::trust_gateway::session_id);
        route.until = route.until.max(now + UNITY_ROUTE_TTL);
        prune(&mut st, now);
        drop(st);
    }

    pub fn live_entry_count(&self) -> usize {
        let now = (self.now)();
        self.state()
            .entries
            .values()
            .filter(|e| e.until > now)
            .count()
    }
}

impl State {
    fn record_strike(&mut self, key: String, now: SystemTime) -> Duration {
        let entry = self.entries.entry(key).or_insert(Entry {
            until: now,
            strikes: 0,
            last_strike: now,
        });
        if entry.strikes > 0 && elapsed(entry.last_strike, now) >= STRIKE_MEMORY {
            entry.strikes = 0;
        }
        if entry.strikes == 0 || elapsed(entry.last_strike, now) >= STRIKE_DEBOUNCE {
            entry.strikes += 1;
            entry.last_strike = now;
        }
        let lease = lease_for(entry.strikes);
        entry.until = entry.until.max(now + lease);
        prune(self, now);
        lease
    }
}

fn has_host(key: &str) -> bool {
    url::Url::parse(key).is_ok_and(|u| u.host_str().is_some_and(|h| !h.is_empty()))
}

fn elapsed(since: SystemTime, now: SystemTime) -> Duration {
    now.duration_since(since).unwrap_or_default()
}

fn prune(st: &mut State, now: SystemTime) {
    st.blocked_until.retain(|_, until| *until > now);
    st.unity.retain(|_, route| route.until > now);
    while st.unity.len() > MAX_ENTRIES {
        let Some(oldest) = st
            .unity
            .iter()
            .min_by_key(|(_, route)| route.until)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        st.unity.remove(&oldest);
    }
    if st.entries.len() <= MAX_ENTRIES {
        return;
    }
    st.entries
        .retain(|_, e| e.until > now || elapsed(e.last_strike, now) < STRIKE_MEMORY);
    while st.entries.len() > MAX_ENTRIES {
        let Some(oldest) = st
            .entries
            .iter()
            .min_by_key(|(_, e)| (e.until, e.last_strike))
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        st.entries.remove(&oldest);
    }
}

pub fn arm(
    cache: Option<&crate::resolve_cache::ResolveCache>,
    hint: Option<&OgFallbackHint>,
    source_url: &str,
) -> (usize, Option<Duration>) {
    if source_url.trim().is_empty() {
        return (0, None);
    }
    let lease = hint.and_then(|h| h.record_load_failure(source_url));
    let evicted = cache.map_or(0, |c| c.evict_by_url(source_url));
    (evicted, lease)
}

pub fn lease_label(lease: Option<Duration>) -> String {
    lease.map_or_else(|| "off".to_owned(), |l| format!("{}m", l.as_secs() / 60))
}
