use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use vrcr_shared::source_url;

use crate::clock::{self, Now};

#[derive(Clone, Copy)]
pub struct ResolveOutcome {
    pub healthy: bool,
    pub resolved: bool,
}

pub const OPEN_THRESHOLD: u32 = 3;
pub const DEFAULT_COOLDOWN: Duration = Duration::from_secs(30);
pub const DEFAULT_VERDICT_TIMEOUT: Duration = Duration::from_secs(25);
pub const PLAYBACK_FAILURE_WINDOW: Duration = Duration::from_secs(10 * 60);
pub const MAX_PLAYBACK_FAILURES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    None,
    Opened,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Closed,
    Open,
    HalfOpenProbe,
    HalfOpenVerdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    Resolves,
    Playback,
}

struct State {
    phase: Phase,
    cause: Cause,
    open_until: SystemTime,
    verdict_since: SystemTime,
    probe: Option<String>,
    resolve_streak: u32,
    playback_failures: VecDeque<(String, SystemTime)>,
}

impl State {
    fn half_open(&self) -> bool {
        matches!(self.phase, Phase::HalfOpenProbe | Phase::HalfOpenVerdict)
    }

    fn is_probe(&self, key: &str) -> bool {
        self.probe.as_deref() == Some(key)
    }

    fn failed_urls(&mut self, key: String, now: SystemTime) -> u32 {
        self.playback_failures
            .retain(|(known, at)| *known != key && elapsed(now, *at) < PLAYBACK_FAILURE_WINDOW);
        self.playback_failures.push_back((key, now));
        while self.playback_failures.len() > MAX_PLAYBACK_FAILURES {
            self.playback_failures.pop_front();
        }
        u32::try_from(self.playback_failures.len()).unwrap_or(u32::MAX)
    }
}

pub struct HealthGate {
    now: Now,
    cooldown: Duration,
    verdict_timeout: Duration,
    state: Mutex<State>,
}

impl Default for HealthGate {
    fn default() -> Self {
        HealthGate::new(DEFAULT_COOLDOWN, DEFAULT_VERDICT_TIMEOUT, clock::system())
    }
}

impl HealthGate {
    pub fn new(cooldown: Duration, verdict_timeout: Duration, now: Now) -> HealthGate {
        HealthGate {
            now,
            cooldown,
            verdict_timeout,
            state: Mutex::new(State {
                phase: Phase::Closed,
                cause: Cause::Resolves,
                open_until: SystemTime::UNIX_EPOCH,
                verdict_since: SystemTime::UNIX_EPOCH,
                probe: None,
                resolve_streak: 0,
                playback_failures: VecDeque::new(),
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn awaiting_probe_verdict(&self, url: &str) -> bool {
        let now = (self.now)();
        let st = self.state();
        st.half_open()
            && st.is_probe(&key(url))
            && elapsed(now, st.verdict_since) < self.verdict_timeout
    }

    pub fn should_short_circuit(&self, mesh_connected: bool, url: &str) -> (bool, Transition) {
        let now = (self.now)();
        let mut st = self.state();
        match st.phase {
            Phase::Open if mesh_connected && now >= st.open_until => {
                st.phase = Phase::HalfOpenProbe;
                st.verdict_since = now;
                st.probe = Some(key(url));
                (false, Transition::None)
            }
            Phase::Open => (true, Transition::None),
            Phase::HalfOpenProbe | Phase::HalfOpenVerdict => {
                if elapsed(now, st.verdict_since) >= self.verdict_timeout {
                    close(&mut st);
                    (false, Transition::Closed)
                } else {
                    let other_url = !st.is_probe(&key(url));
                    (
                        !(st.cause == Cause::Playback && other_url),
                        Transition::None,
                    )
                }
            }
            Phase::Closed => (false, Transition::None),
        }
    }

    pub fn record_resolve_outcome(&self, url: &str, outcome: ResolveOutcome) -> Transition {
        let ResolveOutcome { healthy, resolved } = outcome;
        let now = (self.now)();
        let mut st = self.state();
        let transition = match st.phase {
            Phase::Closed if healthy => {
                st.resolve_streak = 0;
                Transition::None
            }
            Phase::Closed => {
                st.resolve_streak += 1;
                if st.resolve_streak >= OPEN_THRESHOLD {
                    self.open(&mut st, now, Cause::Resolves);
                    Transition::Opened
                } else {
                    Transition::None
                }
            }
            Phase::HalfOpenProbe if !st.is_probe(&key(url)) => Transition::None,
            Phase::HalfOpenProbe if !healthy => {
                let cause = st.cause;
                self.open(&mut st, now, cause);
                Transition::None
            }
            Phase::HalfOpenProbe if resolved => {
                st.phase = Phase::HalfOpenVerdict;
                st.verdict_since = now;
                Transition::None
            }
            Phase::HalfOpenProbe => {
                close(&mut st);
                Transition::Closed
            }
            Phase::Open | Phase::HalfOpenVerdict => Transition::None,
        };
        drop(st);
        transition
    }

    pub fn record_playback_failure(&self, url: &str) -> Transition {
        let now = (self.now)();
        let key = key(url);
        let mut st = self.state();
        let transition = match st.phase {
            Phase::Closed => {
                if st.failed_urls(key, now) >= OPEN_THRESHOLD {
                    self.open(&mut st, now, Cause::Playback);
                    Transition::Opened
                } else {
                    Transition::None
                }
            }
            Phase::HalfOpenProbe | Phase::HalfOpenVerdict => {
                let reopen = st.is_probe(&key) || st.failed_urls(key, now) >= OPEN_THRESHOLD;
                if reopen {
                    let cause = st.cause;
                    self.open(&mut st, now, cause);
                }
                Transition::None
            }
            Phase::Open => Transition::None,
        };
        drop(st);
        transition
    }

    pub fn record_playback_confirmed(&self) -> Transition {
        let mut st = self.state();
        st.playback_failures.clear();
        if st.phase == Phase::Closed {
            return Transition::None;
        }
        close(&mut st);
        drop(st);
        Transition::Closed
    }

    fn open(&self, st: &mut State, now: SystemTime, cause: Cause) {
        st.phase = Phase::Open;
        st.cause = cause;
        st.open_until = now + self.cooldown;
        st.probe = None;
        st.resolve_streak = 0;
        st.playback_failures.clear();
    }
}

fn key(url: &str) -> String {
    source_url::normalize(url)
}

fn elapsed(now: SystemTime, since: SystemTime) -> Duration {
    now.duration_since(since).unwrap_or_default()
}

fn close(st: &mut State) {
    st.phase = Phase::Closed;
    st.probe = None;
    st.resolve_streak = 0;
    st.playback_failures.clear();
}
