use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Duration, SystemTime};

use regex_lite::Regex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use vrcr_shared::console::{Component, Notice, Ux};
use vrcr_shared::first_party::FirstPartyPolicy;
use vrcr_shared::log::Log;
use vrcr_shared::logutil::redact_url;
use vrcr_shared::paths::AppPaths;
use vrcr_shared::source_url;
use vrcr_shared::trust_gateway::{GATEWAY_HOST, extract_target, is_local_gateway_host};
use vrcr_shared::wire::feedback;

use self::startup::Stall;
use self::untrusted_url::UntrustedUrlState;
use crate::clock::Now;
use crate::emitted::{EmittedUrls, Origin, ServedDelivery};
use crate::health::{self, HealthGate, Transition};
use crate::ipc::{Feedback, Mesh};
use crate::local;
use crate::local::store::Manifests;
use crate::monitoring::audio::{self, AudioCheck, NO_SOUND_FIX};
use crate::og_hint::{OgFallbackHint, Rejection};
use crate::relay::RelayActivity;
use crate::resolve_cache::ResolveCache;

pub const AVPRO_OPEN_FAIL_WINDOW: Duration = Duration::from_secs(35);
pub const DELIVERED_HEIGHT_TTL: Duration = Duration::from_secs(10 * 60);
pub const PLAYING_FEEDBACK_INTERVAL: Duration = Duration::from_secs(15);
pub const DEFAULT_SILENT_STALL_WINDOW: Duration = Duration::from_secs(12);
pub const MID_PLAY_AFTER: Duration = Duration::from_secs(30);
pub const MAX_DELIVERED_HEIGHT_ENTRIES: usize = 64;
pub const REPEAT_FAILURE_QUIET: Duration = Duration::from_secs(10);
pub const MAX_REPORTED_FAILURES: usize = 64;
pub const MIN_DELIVERED_HEIGHT: i32 = 16;
pub const MAX_DELIVERED_HEIGHT: i32 = 4320;
pub const DIRECTORY_RESCAN_INTERVAL_MS: i64 = 5000;
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);
pub const MISSING_DIR_INTERVAL: Duration = Duration::from_secs(5);

static AVPRO_OPENING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[AVProVideo\] Opening\s+(\S+)").unwrap_or_else(|error| panic!("{error}"))
});
static SWITCHED_RESOLUTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bSwitched\s+to(?:\s+Resolution)?\s+([0-9]{2,5})x([0-9]{2,5})\b")
        .unwrap_or_else(|error| panic!("{error}"))
});
static AVPRO_STATE_RESOLUTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bfwidth=([0-9]{2,5})\b.*\bfheight=([0-9]{2,5})\b")
        .unwrap_or_else(|error| panic!("{error}"))
});
static AVPRO_PLAYBACK_RESOLUTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\[AVProVideo\] Using playback path:[^\r\n(]*\(([0-9]{2,5})x([0-9]{2,5})@[0-9]+(?:\.[0-9]+)?\)",
    )
    .unwrap_or_else(|error| panic!("{error}"))
});
static AUDIO_DEVICE_COUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"uSpeak: SetInputDevice [0-9]+ \(([0-9]+) total")
        .unwrap_or_else(|error| panic!("{error}"))
});

pub trait PlaybackSink: Send + Sync {
    fn send_playback_feedback(&self, feedback: Feedback);
}

impl<T: Mesh> PlaybackSink for T {
    fn send_playback_feedback(&self, feedback: Feedback) {
        Mesh::send_playback_feedback(self, feedback);
    }
}

pub struct RelayWedge {
    pub activity: Arc<RelayActivity>,
    pub on_wedged: Box<dyn Fn(u16) -> bool + Send + Sync>,
}

const SETUP_CHECK_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SetupPass {
    pub generation: u64,
    pub running: bool,
    pub reported: bool,
}

pub struct SetupProbe {
    pub pass: Box<dyn Fn() -> SetupPass + Send + Sync>,
    pub incomplete: Box<dyn Fn() -> Option<bool> + Send + Sync>,
}

#[derive(Default)]
struct SetupHint {
    generation: Option<u64>,
    checked: Option<SystemTime>,
    incomplete: bool,
    shown: bool,
}

pub struct MonitorDeps {
    pub mesh: Arc<dyn PlaybackSink>,
    pub policy: Arc<RwLock<FirstPartyPolicy>>,
    pub cache: Option<Arc<ResolveCache>>,
    pub stats: Option<Arc<crate::stats::Stats>>,
    pub og_hint: Option<Arc<OgFallbackHint>>,
    pub emitted: Option<Arc<EmittedUrls>>,
    pub health: Option<Arc<HealthGate>>,
    pub local: Option<Arc<Manifests>>,
    pub relay_wedge: Option<RelayWedge>,
    pub setup: Option<SetupProbe>,
    pub wrapper_missing: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    pub on_new_session: Option<Box<dyn Fn() + Send + Sync>>,
    pub audio: Box<dyn Fn() -> AudioCheck + Send + Sync>,
    pub silent_stall_window: Duration,
    pub ux: Ux,
    pub log: Log,
}

impl MonitorDeps {
    pub fn new(
        mesh: Arc<dyn PlaybackSink>,
        policy: Arc<RwLock<FirstPartyPolicy>>,
        ux: Ux,
        log: Log,
    ) -> MonitorDeps {
        MonitorDeps {
            mesh,
            policy,
            cache: None,
            stats: None,
            og_hint: None,
            emitted: None,
            health: None,
            local: None,
            relay_wedge: None,
            setup: None,
            wrapper_missing: None,
            on_new_session: None,
            audio: Box::new(audio::check_default),
            silent_stall_window: DEFAULT_SILENT_STALL_WINDOW,
            ux,
            log,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Recovery {
    pub evicted: usize,
    pub og_hint_armed: bool,
}

impl Recovery {
    fn suffix(self) -> String {
        let mut text = String::new();
        if self.evicted > 0 {
            let _ = write!(text, " evicted={}", self.evicted);
        }
        if self.og_hint_armed {
            text.push_str(" og_hint=armed");
        }
        text
    }
}

#[derive(Default)]
struct Tail {
    offset: u64,
    partial: Vec<u8>,
    untrusted_urls: UntrustedUrlState,
}

struct Playing {
    url: String,
    opened_at: SystemTime,
    next: SystemTime,
}

pub fn default_vrc_dir() -> PathBuf {
    AppPaths::from_env()
        .local_low()
        .join("VRChat")
        .join("VRChat")
}

pub fn should_rescan_directory(has_current_file: bool, ms_since_last_scan: i64) -> bool {
    !has_current_file || !(0..DIRECTORY_RESCAN_INTERVAL_MS).contains(&ms_since_last_scan)
}

pub fn initial_read_offset_for_new_file(file_length: u64, first_file: bool) -> u64 {
    if first_file { file_length } else { 0 }
}

fn parse_resolution(word: &str, host: &str) -> Option<(i32, i32)> {
    let (width, height) = (word.parse::<i32>().ok()?, host.parse::<i32>().ok()?);
    ((16..=16_384).contains(&width)
        && (MIN_DELIVERED_HEIGHT..=MAX_DELIVERED_HEIGHT).contains(&height))
    .then_some((width, height))
}

pub fn parse_observed_resolution(line: &str) -> Option<(i32, i32)> {
    for pattern in [
        &AVPRO_PLAYBACK_RESOLUTION,
        &SWITCHED_RESOLUTION,
        &AVPRO_STATE_RESOLUTION,
    ] {
        if let Some(captures) = pattern.captures(line)
            && let Some(resolution) = parse_resolution(&captures[1], &captures[2])
        {
            return Some(resolution);
        }
    }
    None
}

fn elapsed_ms(start: SystemTime, now: SystemTime) -> i32 {
    let ms = now.duration_since(start).unwrap_or_default().as_millis();
    i32::try_from(ms).unwrap_or(i32::MAX)
}

fn is_log_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("output_log") && lower.ends_with(".txt")
}

fn find_latest_log_file(dir: &Path) -> Option<(PathBuf, u64)> {
    let mut best: Option<(SystemTime, PathBuf, u64)> = None;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        if !entry.file_name().to_str().is_some_and(is_log_file) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(time, _, _)| modified > *time) {
            best = Some((modified, entry.path(), meta.len()));
        }
    }
    best.map(|(_, path, len)| (path, len))
}

pub struct VrcLogMonitor {
    deps: MonitorDeps,
    vrc_dir: PathBuf,
    current: Option<PathBuf>,
    tails: HashMap<PathBuf, Tail>,
    partial: Vec<u8>,
    last_scan: Option<SystemTime>,
    last_opening: Option<(String, SystemTime)>,
    active: Option<(String, SystemTime)>,
    stall: Option<Stall>,
    playing: Option<Playing>,
    confirmed_play: Option<(String, SystemTime)>,
    delivered: HashMap<String, (i32, SystemTime)>,
    reported_failures: HashMap<String, SystemTime>,
    avpro_sources: HashMap<String, SystemTime>,
    audio_missing: bool,
    player_error: Option<String>,
    active_playback_id: Option<String>,
    setup_hint: SetupHint,
    wrapper_hint_shown: bool,
    untrusted_urls: UntrustedUrlState,
}

impl VrcLogMonitor {
    pub fn new(deps: MonitorDeps, vrc_dir: PathBuf) -> VrcLogMonitor {
        VrcLogMonitor {
            deps,
            vrc_dir,
            current: None,
            tails: HashMap::new(),
            partial: Vec::new(),
            last_scan: None,
            last_opening: None,
            active: None,
            stall: None,
            playing: None,
            confirmed_play: None,
            delivered: HashMap::new(),
            reported_failures: HashMap::new(),
            avpro_sources: HashMap::new(),
            audio_missing: false,
            player_error: None,
            active_playback_id: None,
            setup_hint: SetupHint::default(),
            wrapper_hint_shown: false,
            untrusted_urls: UntrustedUrlState::default(),
        }
    }

    pub fn vrc_dir(&self) -> &Path {
        &self.vrc_dir
    }

    pub fn last_opened_url(&self) -> Option<&str> {
        self.last_opening.as_ref().map(|(url, _)| url.as_str())
    }

    pub fn audio_devices_missing(&self) -> bool {
        self.audio_missing
    }

    pub fn stall_armed(&self) -> bool {
        self.stall.is_some()
    }

    pub fn playing_feedback_url(&self) -> Option<&str> {
        self.playing.as_ref().map(|playing| playing.url.as_str())
    }

    pub fn observed_delivered_height(&mut self, url: &str, now: SystemTime) -> Option<i32> {
        let canonical = self.canonical(url);
        self.delivered_height(&canonical, now)
    }

    pub fn canonical(&self, url: &str) -> String {
        extract_target(url)
            .filter(|text| self.policy().is_playback_proxy_url(text))
            .unwrap_or_else(|| url.to_owned())
    }

    fn policy(&self) -> std::sync::RwLockReadGuard<'_, FirstPartyPolicy> {
        self.deps
            .policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn is_attributed(&self, url: &str) -> bool {
        !url.is_empty()
            && (self.policy().is_playback_proxy_url(&self.canonical(url))
                || self.origin(url).is_some())
    }

    fn confirm_route(&self, url: &str) {
        let Some(hint) = &self.deps.og_hint else {
            return;
        };
        let (source, request_id) = if local::is_play_url(url) {
            (
                self.deps.local.as_ref().and_then(|plays| plays.source(url)),
                None,
            )
        } else if let Some(origin) = self.origin(url) {
            (Some(origin.source_url), origin.correlation_id)
        } else {
            (self.relay_source(url), None)
        };
        let Some(source) = source else {
            return;
        };
        if hint.try_clear(&source) {
            self.deps.log.line(&format!(
                "[vrclog] playback confirmed, failure hint cleared url={}",
                redact_url(&source)
            ));
        }
        if hint.clear_unity_route(&source, request_id.as_deref()) {
            self.deps.log.line(&format!(
                "[vrclog] playback confirmed on AVPro, Unity route cleared url={}",
                redact_url(&source)
            ));
        }
    }

    fn relay_source(&self, url: &str) -> Option<String> {
        let parsed = url::Url::parse(url.trim()).ok()?;
        if !parsed.host_str().is_some_and(is_local_gateway_host) {
            return None;
        }
        self.deps
            .stats
            .as_ref()?
            .playback
            .source_for_path(parsed.path())
    }

    fn confirm_playback(&self, url: &str) {
        if let Some(stats) = &self.deps.stats {
            stats.playback.reset_video_failure(&self.canonical(url));
        }
        if local::is_play_url(url) {
            if let Some(plays) = &self.deps.local {
                plays.confirmed(url);
            }
            return;
        }
        if let Some(plays) = &self.deps.local {
            plays.played_elsewhere();
        }
        let Some(gate) = &self.deps.health else {
            return;
        };
        if !self.is_attributed(url) {
            return;
        }
        if gate.record_playback_confirmed() == Transition::Closed {
            self.deps.ux.resolver_restored();
            self.deps.ux.log_success(
                Component::VrcLog,
                "resolver restored -- mesh resolving re-enabled",
            );
        }
    }

    pub fn poll_once(&mut self, now: SystemTime) {
        if self.setup_hint.checked.is_some() {
            let _ = self.setup_hint_due(now);
        }
        self.refresh_wrapper_hint();
        let since = self.last_scan.map_or(i64::MAX, |time| {
            now.duration_since(time).map_or(-1, |duration| {
                i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
            })
        });
        let current_meta = || {
            self.current.as_ref().and_then(|path| {
                fs::metadata(path)
                    .ok()
                    .filter(|metadata| metadata.is_file())
                    .map(|metadata| (path.clone(), metadata.len()))
            })
        };
        let latest = if should_rescan_directory(self.current.is_some(), since) {
            self.last_scan = Some(now);
            find_latest_log_file(&self.vrc_dir)
        } else if let Some(found) = current_meta() {
            Some(found)
        } else {
            self.last_scan = Some(now);
            find_latest_log_file(&self.vrc_dir)
        };
        let Some((path, len)) = latest else { return };
        if self.current.as_ref() != Some(&path) {
            self.switch_to(path.clone(), len);
        }
        let offset = self.tails.get(&path).map_or(0, |tail| tail.offset);
        if len > offset {
            if let Some(bytes) = read_from(&path, offset) {
                if let Some(tail) = self.tails.get_mut(&path) {
                    tail.offset =
                        offset + u64::try_from(bytes.len()).expect("length fits the byte counter");
                }
                let content = if offset == 0 {
                    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)
                } else {
                    &bytes[..]
                };
                self.process_bytes(content, now);
            }
        } else if len < offset {
            if let Some(tail) = self.tails.get_mut(&path) {
                *tail = Tail::default();
            }
            self.partial.clear();
            self.untrusted_urls = UntrustedUrlState::default();
        }
    }

    fn switch_to(&mut self, path: PathBuf, len: u64) {
        let first_file = self.current.is_none();
        if let Some(old) = self.current.take()
            && let Some(tail) = self.tails.get_mut(&old)
        {
            tail.partial = std::mem::take(&mut self.partial);
            tail.untrusted_urls = self.untrusted_urls;
        }
        let seen_before = self.tails.contains_key(&path);
        let tail = self.tails.entry(path.clone()).or_insert_with(|| {
            let offset = initial_read_offset_for_new_file(len, first_file);
            Tail::from_log(&path, offset)
        });
        self.partial = std::mem::take(&mut tail.partial);
        self.untrusted_urls = tail.untrusted_urls;
        self.current = Some(path);
        self.audio_missing = false;
        if !seen_before
            && !first_file
            && let Some(cb) = &self.deps.on_new_session
        {
            cb();
        }
    }

    pub fn process_text(&mut self, content: &str, now: SystemTime) {
        self.process_bytes(content.as_bytes(), now);
    }

    pub fn process_bytes(&mut self, content: &[u8], now: SystemTime) {
        let mut pending = std::mem::take(&mut self.partial);
        pending.extend_from_slice(content);
        let Some(last_nl) = pending.iter().rposition(|&byte| byte == b'\n') else {
            self.partial = pending;
            return;
        };
        self.partial = pending[last_nl + 1..].to_vec();
        for raw in pending[..last_nl].split(|&byte| byte == b'\n') {
            let text = String::from_utf8_lossy(raw);
            let line = text.trim();
            if !line.is_empty() {
                self.process_line(line, now);
            }
        }
    }

    fn setup_hint_due(&mut self, now: SystemTime) -> bool {
        let Some(probe) = &self.deps.setup else {
            return false;
        };
        let pass = (probe.pass)();
        if pass.running {
            return false;
        }
        let hint = &mut self.setup_hint;
        if hint.generation != Some(pass.generation) {
            *hint = SetupHint {
                generation: Some(pass.generation),
                shown: pass.reported,
                ..SetupHint::default()
            };
        }
        if hint.checked.is_none_or(|checked| {
            now.duration_since(checked).unwrap_or_default() >= SETUP_CHECK_INTERVAL
        }) {
            let incomplete = (probe.incomplete)();
            if (probe.pass)() != pass {
                return false;
            }
            hint.checked = Some(now);
            if let Some(incomplete) = incomplete {
                hint.incomplete = incomplete;
                if !incomplete {
                    hint.shown = false;
                }
            }
        }
        hint.incomplete && !hint.shown
    }

    fn refresh_wrapper_hint(&mut self) {
        if self.wrapper_hint_shown
            && self
                .deps
                .wrapper_missing
                .as_ref()
                .is_some_and(|check| !check())
        {
            self.wrapper_hint_shown = false;
        }
    }

    pub fn spawn(mut self, now: Now, cancel: CancellationToken) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let dir_present = self.vrc_dir.is_dir();
                if dir_present {
                    self.poll_once(now());
                }
                let time = now();
                self.fire_due(time);
                let mut wait = if dir_present {
                    POLL_INTERVAL
                } else {
                    MISSING_DIR_INTERVAL
                };
                if let Some(deadline) = self.next_deadline() {
                    wait = wait.min(deadline.duration_since(time).unwrap_or_default());
                }
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                }
            }
        })
    }
}

fn read_from(path: &Path, offset: u64) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(buf)
}

mod non_avpro;
mod playback;
mod recovery;
mod startup;
mod unity_route;
mod untrusted_url;
