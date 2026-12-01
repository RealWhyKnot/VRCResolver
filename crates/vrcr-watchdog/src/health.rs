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
        let state = self.state();
        state.half_open()
            && state.is_probe(&key(url))
            && elapsed(now, state.verdict_since) < self.verdict_timeout
    }

    pub fn should_short_circuit(&self, mesh_connected: bool, url: &str) -> (bool, Transition) {
        let now = (self.now)();
        let mut state = self.state();
        match state.phase {
            Phase::Open if mesh_connected && now >= state.open_until => {
                state.phase = Phase::HalfOpenProbe;
                state.verdict_since = now;
                state.probe = Some(key(url));
                (false, Transition::None)
            }
            Phase::Open => (true, Transition::None),
            Phase::HalfOpenProbe | Phase::HalfOpenVerdict => {
                if elapsed(now, state.verdict_since) >= self.verdict_timeout {
                    close(&mut state);
                    (false, Transition::Closed)
                } else {
                    let other_url = !state.is_probe(&key(url));
                    (
                        !(state.cause == Cause::Playback && other_url),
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
        let mut state = self.state();
        let transition = match state.phase {
            Phase::Closed if healthy => {
                state.resolve_streak = 0;
                Transition::None
            }
            Phase::Closed => {
                state.resolve_streak += 1;
                if state.resolve_streak >= OPEN_THRESHOLD {
                    self.open(&mut state, now, Cause::Resolves);
                    Transition::Opened
                } else {
                    Transition::None
                }
            }
            Phase::HalfOpenProbe if !state.is_probe(&key(url)) => Transition::None,
            Phase::HalfOpenProbe if !healthy => {
                let cause = state.cause;
                self.open(&mut state, now, cause);
                Transition::None
            }
            Phase::HalfOpenProbe if resolved => {
                state.phase = Phase::HalfOpenVerdict;
                state.verdict_since = now;
                Transition::None
            }
            Phase::HalfOpenProbe => {
                close(&mut state);
                Transition::Closed
            }
            Phase::Open | Phase::HalfOpenVerdict => Transition::None,
        };
        drop(state);
        transition
    }

    pub fn record_playback_failure(&self, url: &str) -> Transition {
        let now = (self.now)();
        let key = key(url);
        let mut state = self.state();
        let transition = match state.phase {
            Phase::Closed => {
                if state.failed_urls(key, now) >= OPEN_THRESHOLD {
                    self.open(&mut state, now, Cause::Playback);
                    Transition::Opened
                } else {
                    Transition::None
                }
            }
            Phase::HalfOpenProbe | Phase::HalfOpenVerdict => {
                let reopen = state.is_probe(&key) || state.failed_urls(key, now) >= OPEN_THRESHOLD;
                if reopen {
                    let cause = state.cause;
                    self.open(&mut state, now, cause);
                }
                Transition::None
            }
            Phase::Open => Transition::None,
        };
        drop(state);
        transition
    }

    pub fn record_playback_confirmed(&self) -> Transition {
        let mut state = self.state();
        state.playback_failures.clear();
        if state.phase == Phase::Closed {
            return Transition::None;
        }
        close(&mut state);
        drop(state);
        Transition::Closed
    }

    fn open(&self, state: &mut State, now: SystemTime, cause: Cause) {
        state.phase = Phase::Open;
        state.cause = cause;
        state.open_until = now + self.cooldown;
        state.probe = None;
        state.resolve_streak = 0;
        state.playback_failures.clear();
    }
}

fn key(url: &str) -> String {
    source_url::normalize(url)
}

fn elapsed(now: SystemTime, since: SystemTime) -> Duration {
    now.duration_since(since).unwrap_or_default()
}

fn close(state: &mut State) {
    state.phase = Phase::Closed;
    state.probe = None;
    state.resolve_streak = 0;
    state.playback_failures.clear();
}
