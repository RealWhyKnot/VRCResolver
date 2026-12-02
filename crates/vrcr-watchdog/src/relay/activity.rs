use std::collections::HashMap;
use std::sync::Mutex;
use std::time::SystemTime;

use url::Url;
use vrcr_shared::trust_gateway::GATEWAY_HOST;

const MAX_TRACKED: usize = 512;

#[derive(Default)]
pub struct RelayActivity {
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    order: u64,
    plays: HashMap<String, Visit>,
}

struct Visit {
    order: u64,
    get: Option<SystemTime>,
}

impl RelayActivity {
    pub fn new() -> RelayActivity {
        RelayActivity::default()
    }

    pub fn record(&self, path: &str) {
        let Some(id) = play_id(path) else {
            return;
        };
        let mut seen = self.seen.lock().unwrap_or_else(|error| error.into_inner());
        seen.order += 1;
        let order = seen.order;
        seen.plays
            .entry(id.to_owned())
            .and_modify(|visit| visit.order = order)
            .or_insert(Visit { order, get: None });
        if seen.plays.len() > MAX_TRACKED {
            let mut by_age: Vec<(u64, String)> = seen
                .plays
                .iter()
                .map(|(key, visit)| (visit.order, key.clone()))
                .collect();
            by_age.sort_unstable();
            let drop = seen.plays.len() - MAX_TRACKED / 2;
            for (_, key) in by_age.into_iter().take(drop) {
                seen.plays.remove(&key);
            }
        }
    }

    pub fn record_get(&self, path: &str, now: SystemTime) {
        self.record(path);
        let Some(id) = play_id(path) else {
            return;
        };
        if let Some(visit) = self
            .seen
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .plays
            .get_mut(id)
        {
            visit.get = Some(now);
        }
    }

    pub fn get_since(&self, opened_url: &str, since: SystemTime) -> bool {
        let Ok(url) = Url::parse(opened_url) else {
            return false;
        };
        if !url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(GATEWAY_HOST))
        {
            return false;
        }
        let Some(id) = play_id(url.path()) else {
            return false;
        };
        self.seen
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .plays
            .get(id)
            .and_then(|visit| visit.get)
            .is_some_and(|at| at >= since)
    }

    pub fn wedged_port(&self, opened_url: &str) -> Option<u16> {
        let url = Url::parse(opened_url).ok()?;
        if !url.host_str()?.eq_ignore_ascii_case(GATEWAY_HOST) {
            return None;
        }
        let id = play_id(url.path())?;
        let port = url.port_or_known_default()?;
        let seen = self.seen.lock().unwrap_or_else(|error| error.into_inner());
        (!seen.plays.contains_key(id)).then_some(port)
    }

    pub fn contacted(&self, opened_url: &str) -> bool {
        let Ok(url) = Url::parse(opened_url) else {
            return false;
        };
        if !url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(GATEWAY_HOST))
        {
            return false;
        }
        play_id(url.path()).is_some_and(|id| {
            self.seen
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .plays
                .contains_key(id)
        })
    }

    pub fn tracked(&self) -> usize {
        self.seen
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .plays
            .len()
    }
}

pub fn play_id(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/play/")?;
    let id = rest.split('/').next().unwrap_or_default();
    (!id.is_empty()).then_some(id)
}
