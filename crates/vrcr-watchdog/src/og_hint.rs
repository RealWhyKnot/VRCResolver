use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use vrcr_shared::source_url;
use vrcr_shared::wire::{MediaKind, Player};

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
pub const TRANSIENT_RETRIES: usize = 2;
pub const TRANSIENT_MEMORY: Duration = Duration::from_secs(10 * 60);
pub const TRANSIENT_EXCUSE: Duration = Duration::from_secs(60);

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

struct UnityServed {
    until: SystemTime,
    delivery: Option<ServedDelivery>,
    session: Option<String>,
}

struct UnityAsk {
    at: SystemTime,
    player: Player,
    format: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct UnityRouteKey {
    source: String,
    format: Option<String>,
}

struct RequestRoute {
    at: SystemTime,
    player: Player,
    route: UnityRouteKey,
}

struct Transient {
    count: usize,
    last: SystemTime,
    excuse_until: Option<SystemTime>,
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
    unity_routes: HashMap<UnityRouteKey, SystemTime>,
    unity_served: HashMap<String, UnityServed>,
    unity_asks: HashMap<String, UnityAsk>,
    request_routes: HashMap<String, RequestRoute>,
    transient: HashMap<String, Transient>,
    confirmed: HashMap<String, SystemTime>,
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
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn record_load_failure(&self, source_url: &str) -> Option<Duration> {
        let key = key(source_url)?;
        let now = (self.now)();
        let mut state = self.state();
        if state.take_excuse(&key, now) {
            return None;
        }
        let lease = state.record_strike(key, now);
        drop(state);
        Some(lease)
    }

    pub fn record_gateway_failure(&self, source_url: &str) -> Option<Duration> {
        self.record_transient(source_url, true)
    }

    pub fn record_mid_play_failure(&self, source_url: &str) -> Option<Duration> {
        self.record_transient(source_url, false)
    }

    fn record_transient(&self, source_url: &str, excuse_echo: bool) -> Option<Duration> {
        let key = key(source_url)?;
        let now = (self.now)();
        let mut state = self.state();
        let transient = state.transient.entry(key.clone()).or_insert(Transient {
            count: 0,
            last: now,
            excuse_until: None,
        });
        if elapsed(transient.last, now) >= TRANSIENT_MEMORY {
            transient.count = 0;
        }
        transient.count += 1;
        transient.last = now;
        if transient.count <= TRANSIENT_RETRIES {
            if excuse_echo {
                transient.excuse_until = Some(now + TRANSIENT_EXCUSE);
            }
            prune(&mut state, now);
            return None;
        }
        let lease = state.record_strike(key, now);
        drop(state);
        Some(lease)
    }

    pub fn played_since(&self, source_url: &str, since: SystemTime) -> bool {
        key(source_url).is_some_and(|key| {
            self.state()
                .confirmed
                .get(&key)
                .is_some_and(|at| *at >= since)
        })
    }

    pub fn should_prefer_og(&self, source_url: &str) -> bool {
        !self.is_og_blocked(source_url) && self.remaining(source_url).is_some()
    }

    pub fn remaining(&self, source_url: &str) -> Option<Duration> {
        let key = key(source_url)?;
        let now = (self.now)();
        let until = self.state().entries.get(&key)?.until;
        until
            .duration_since(now)
            .ok()
            .filter(|duration| !duration.is_zero())
    }

    pub fn strikes(&self, source_url: &str) -> usize {
        key(source_url)
            .and_then(|key| self.state().entries.get(&key).map(|entry| entry.strikes))
            .unwrap_or(0)
    }

    pub fn try_clear(&self, source_url: &str) -> bool {
        let Some(key) = key(source_url) else {
            return false;
        };
        let now = (self.now)();
        let mut state = self.state();
        state.blocked_until.remove(&key);
        state.confirmed.insert(key.clone(), now);
        prune(&mut state, now);
        state
            .entries
            .remove(&key)
            .is_some_and(|entry| entry.until > now)
    }

    pub fn record_og_blocked(&self, source_url: &str) -> bool {
        let Some(key) = key(source_url).filter(|key| has_host(key)) else {
            return false;
        };
        let was_blocked = self.is_og_blocked(source_url);
        let now = (self.now)();
        let mut state = self.state();
        state.blocked_until.insert(key, now + OG_BLOCKED_TTL);
        prune(&mut state, now);
        drop(state);
        !was_blocked
    }

    pub fn is_og_blocked(&self, source_url: &str) -> bool {
        let Some(key) = key(source_url) else {
            return false;
        };
        let now = (self.now)();
        let mut state = self.state();
        match state.blocked_until.get(&key) {
            None => false,
            Some(until) if *until > now => true,
            Some(_) => {
                state.blocked_until.remove(&key);
                false
            }
        }
    }

    pub fn record_non_avpro_rejection(&self, source_url: &str) -> Rejection {
        self.record_player_rejection(source_url, Some(source_url), None)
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
        let mut state = self.state();
        let (key, served) = state.unity_served.iter_mut().find(|(_, served)| {
            served.until > now
                && served.session.as_deref() == Some(&session)
                && served
                    .delivery
                    .as_ref()
                    .is_some_and(|delivery| delivery.resolved_url == resolved)
        })?;
        if !is_recent(&served.delivery.as_ref()?.source_url) {
            return None;
        }
        let key = key.clone();
        let delivery = served.delivery.take()?;
        let lease = state.record_strike(key, now);
        drop(state);
        Some((Rejection::Native(Some(lease)), delivery))
    }

    pub(crate) fn record_player_rejection(
        &self,
        source_url: &str,
        observed_url: Option<&str>,
        request_id: Option<&str>,
    ) -> Option<(Rejection, Option<ServedDelivery>)> {
        let Some(key) = key(source_url) else {
            return Some((Rejection::Native(None), None));
        };
        let now = (self.now)();
        let session = observed_url.and_then(vrcr_shared::trust_gateway::session);
        let mut state = self.state();
        if let Some(served) = state
            .unity_served
            .get_mut(&key)
            .filter(|served| served.until > now)
        {
            if served.session.is_some() && session.is_some() {
                return None;
            }
            if let (Some(observed), Some(delivery)) = (observed_url, served.delivery.as_ref()) {
                let canonical = vrcr_shared::trust_gateway::extract_target(observed);
                let observed = canonical.as_deref().unwrap_or(observed);
                if observed != delivery.resolved_url
                    && !source_url::same_source(observed, source_url)
                {
                    return None;
                }
                let delivery = served.delivery.take();
                let lease = state.record_strike(key, now);
                drop(state);
                return Some((Rejection::Native(Some(lease)), delivery));
            }
        }
        let asked = state.rejected_ask(&key, request_id, now);
        if asked
            .as_ref()
            .is_some_and(|(player, _)| *player != Player::AvPro)
        {
            return Some((Rejection::Native(None), None));
        }
        let route = UnityRouteKey {
            source: key,
            format: asked.and_then(|(_, format)| format),
        };
        let until = state.unity_routes.entry(route).or_insert(now);
        if *until <= now {
            *until = now + UNITY_ROUTE_TTL;
        }
        prune(&mut state, now);
        drop(state);
        Some((Rejection::TryUnity, None))
    }

    pub fn prefers_unity(&self, source_url: &str) -> bool {
        let Some(key) = key(source_url) else {
            return false;
        };
        let now = (self.now)();
        self.state()
            .unity_routes
            .iter()
            .any(|(route, until)| route.source == key && *until > now)
    }

    pub fn prefers_unity_for(&self, source_url: &str, format_argument: Option<&str>) -> bool {
        let Some(key) = key(source_url) else {
            return false;
        };
        let route = UnityRouteKey {
            source: key,
            format: format_argument.map(str::to_owned),
        };
        let now = (self.now)();
        self.state()
            .unity_routes
            .get(&route)
            .is_some_and(|until| *until > now)
    }

    pub fn note_request(
        &self,
        source_url: &str,
        player: Player,
        format_argument: Option<&str>,
        request_id: &str,
    ) {
        let Some(key) = key(source_url) else {
            return;
        };
        let now = (self.now)();
        let format = format_argument.map(str::to_owned);
        let mut state = self.state();
        if !request_id.is_empty() {
            state.request_routes.insert(
                request_id.to_owned(),
                RequestRoute {
                    at: now,
                    player,
                    route: UnityRouteKey {
                        source: key.clone(),
                        format: format.clone(),
                    },
                },
            );
        }
        state.unity_asks.insert(
            key,
            UnityAsk {
                at: now,
                player,
                format,
            },
        );
        prune(&mut state, now);
        drop(state);
    }

    pub fn clear_unity_route(&self, source_url: &str, request_id: Option<&str>) -> bool {
        let Some(key) = key(source_url) else {
            return false;
        };
        let now = (self.now)();
        let mut state = self.state();
        let cleared = if let Some(id) = request_id {
            let format = state
                .request_routes
                .get(id)
                .filter(|asked| asked.route.source == key)
                .and_then(|asked| asked.route.format.clone());
            let route = UnityRouteKey {
                source: key,
                format,
            };
            state
                .unity_routes
                .remove(&route)
                .is_some_and(|until| until > now)
        } else {
            state
                .unity_routes
                .extract_if(|route, _| route.source == key)
                .fold(false, |cleared, (_, until)| cleared || until > now)
        };
        drop(state);
        cleared
    }

    pub fn forget_unity_routes(&self) -> usize {
        let mut state = self.state();
        let routes = state.unity_routes.len();
        state.unity_routes.clear();
        state.unity_served.clear();
        state.unity_asks.clear();
        state.request_routes.clear();
        drop(state);
        routes
    }

    pub fn unity_served(&self, source_url: &str, resolved_url: &str) {
        self.unity_served_for_request(
            ServedDelivery {
                source_url: source_url.to_owned(),
                resolved_url: resolved_url.to_owned(),
                correlation_id: None,
                candidate: None,
                media_kind: MediaKind::Unknown,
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
        let mut state = self.state();
        state.unity_served.insert(
            key,
            UnityServed {
                until: now + UNITY_ROUTE_TTL,
                delivery: Some(delivery),
                session: request_id.map(vrcr_shared::trust_gateway::session_id),
            },
        );
        prune(&mut state, now);
        drop(state);
    }

    pub fn live_entry_count(&self) -> usize {
        let now = (self.now)();
        self.state()
            .entries
            .values()
            .filter(|entry| entry.until > now)
            .count()
    }
}

impl State {
    fn rejected_ask(
        &self,
        key: &str,
        request_id: Option<&str>,
        now: SystemTime,
    ) -> Option<(Player, Option<String>)> {
        let by_request = request_id
            .and_then(|id| self.request_routes.get(id))
            .filter(|asked| asked.route.source == key && elapsed(asked.at, now) < UNITY_ROUTE_TTL)
            .map(|asked| (asked.player, asked.route.format.clone()));
        by_request.or_else(|| {
            self.unity_asks
                .get(key)
                .filter(|ask| ask_is_live(ask, now))
                .map(|ask| (ask.player, ask.format.clone()))
        })
    }

    fn take_excuse(&mut self, key: &str, now: SystemTime) -> bool {
        self.transient
            .get_mut(key)
            .and_then(|transient| transient.excuse_until.take())
            .is_some_and(|until| until > now)
    }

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
    url::Url::parse(key).is_ok_and(|url| url.host_str().is_some_and(|host| !host.is_empty()))
}

fn elapsed(since: SystemTime, now: SystemTime) -> Duration {
    now.duration_since(since).unwrap_or_default()
}

fn ask_is_live(ask: &UnityAsk, now: SystemTime) -> bool {
    elapsed(ask.at, now) < UNITY_ROUTE_TTL
}

fn keep_newest<Key: Clone + Eq + std::hash::Hash, Entry>(
    map: &mut HashMap<Key, Entry>,
    age: impl Fn(&Entry) -> SystemTime,
) {
    while map.len() > MAX_ENTRIES {
        let Some(oldest) = map
            .iter()
            .min_by_key(|(_, value)| age(value))
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        map.remove(&oldest);
    }
}

fn prune(state: &mut State, now: SystemTime) {
    state.blocked_until.retain(|_, until| *until > now);
    state
        .transient
        .retain(|_, transient| elapsed(transient.last, now) < TRANSIENT_MEMORY);
    keep_newest(&mut state.transient, |transient| transient.last);
    state
        .confirmed
        .retain(|_, at| elapsed(*at, now) < STRIKE_MEMORY);
    keep_newest(&mut state.confirmed, |at| *at);
    state.unity_routes.retain(|_, until| *until > now);
    keep_newest(&mut state.unity_routes, |until| *until);
    state.unity_served.retain(|_, served| served.until > now);
    keep_newest(&mut state.unity_served, |served| served.until);
    state.unity_asks.retain(|_, ask| ask_is_live(ask, now));
    keep_newest(&mut state.unity_asks, |ask| ask.at);
    state
        .request_routes
        .retain(|_, asked| elapsed(asked.at, now) < UNITY_ROUTE_TTL);
    keep_newest(&mut state.request_routes, |asked| asked.at);
    if state.entries.len() <= MAX_ENTRIES {
        return;
    }
    state
        .entries
        .retain(|_, entry| entry.until > now || elapsed(entry.last_strike, now) < STRIKE_MEMORY);
    while state.entries.len() > MAX_ENTRIES {
        let Some(oldest) = state
            .entries
            .iter()
            .min_by_key(|(_, entry)| (entry.until, entry.last_strike))
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        state.entries.remove(&oldest);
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
    let lease = hint.and_then(|fallback_hint| fallback_hint.record_load_failure(source_url));
    let evicted = cache.map_or(0, |resolve_cache| resolve_cache.evict_by_url(source_url));
    (evicted, lease)
}

pub fn lease_label(lease: Option<Duration>) -> String {
    lease.map_or_else(
        || "off".to_owned(),
        |duration| format!("{}m", duration.as_secs() / 60),
    )
}
