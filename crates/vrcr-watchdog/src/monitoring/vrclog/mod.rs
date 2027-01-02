use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Duration, SystemTime};

use regex_lite::Regex;
use vrcr_shared::console::{Component, Console, Notice};
use vrcr_shared::first_party::FirstPartyPolicy;
use vrcr_shared::log::Log;
use vrcr_shared::logutil::redact_url;
use vrcr_shared::source_url;
use vrcr_shared::trust_gateway::{GATEWAY_HOST, extract_target, is_local_gateway_host};
use vrcr_shared::wire::feedback;

use self::startup::Stall;
use self::tail::Tail;
pub use self::tail::{
    default_vrchat_dir, initial_read_offset_for_new_file, should_rescan_directory,
};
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
    Regex::new(
        r"(?i)\[(?:Video Playback|AVProVideo)\]\s+Switched\s+to(?:\s+Resolution)?\s+([0-9]{2,5})x([0-9]{2,5})\b",
    )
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
static AVPRO_AUDIO_ONLY_PLAYBACK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[AVProVideo\] Using playback path:[^\r\n(]*\(0x0@0(?:\.0+)?\)")
        .unwrap_or_else(|error| panic!("{error}"))
});
static AUDIO_DEVICE_COUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"uSpeak: SetInputDevice [0-9]+ \(([0-9]+) total")
        .unwrap_or_else(|error| panic!("{error}"))
});

pub trait PlaybackSink: Send + Sync {
    fn send_playback_feedback(&self, feedback: Feedback);
}

impl<MeshClient: Mesh> PlaybackSink for MeshClient {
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

pub struct MonitorDependencies {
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
    pub console: Console,
    pub log: Log,
}

impl MonitorDependencies {
    pub fn new(
        mesh: Arc<dyn PlaybackSink>,
        policy: Arc<RwLock<FirstPartyPolicy>>,
        console: Console,
        log: Log,
    ) -> MonitorDependencies {
        MonitorDependencies {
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
            console,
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

struct Playing {
    url: String,
    opened_at: SystemTime,
    next: SystemTime,
}

fn parse_resolution(word: &str, host: &str) -> Option<(i32, i32)> {
    let (width, height) = (word.parse::<i32>().ok()?, host.parse::<i32>().ok()?);
    ((16..=16_384).contains(&width)
        && (MIN_DELIVERED_HEIGHT..=MAX_DELIVERED_HEIGHT).contains(&height))
    .then_some((width, height))
}

pub(super) fn is_candidate_log_line(line: &str) -> bool {
    const KEYWORDS: [&str; 9] = [
        "video",
        "behaviour",
        "uspeak:",
        "fwidth=",
        "untrusted",
        "accessdenied",
        "playererror",
        "player error",
        "mediaerror",
    ];
    KEYWORDS
        .iter()
        .any(|keyword| vrcr_shared::url_guard::contains_ignore_case(line, keyword))
}

pub fn parse_observed_resolution(line: &str) -> Option<(i32, i32)> {
    if vrcr_shared::url_guard::contains_ignore_case(line, "using playback path:")
        && let Some(captures) = AVPRO_PLAYBACK_RESOLUTION.captures(line)
        && let Some(resolution) = parse_resolution(&captures[1], &captures[2])
    {
        return Some(resolution);
    }
    if vrcr_shared::url_guard::contains_ignore_case(line, "switched")
        && let Some(captures) = SWITCHED_RESOLUTION.captures(line)
        && let Some(resolution) = parse_resolution(&captures[1], &captures[2])
    {
        return Some(resolution);
    }
    if vrcr_shared::url_guard::contains_ignore_case(line, "fwidth=")
        && let Some(captures) = AVPRO_STATE_RESOLUTION.captures(line)
        && let Some(resolution) = parse_resolution(&captures[1], &captures[2])
    {
        return Some(resolution);
    }
    None
}

pub fn is_audio_only_playback_path(line: &str) -> bool {
    vrcr_shared::url_guard::contains_ignore_case(line, "using playback path:")
        && vrcr_shared::url_guard::contains_ignore_case(line, "0x0@0")
        && AVPRO_AUDIO_ONLY_PLAYBACK.is_match(line)
}

pub fn is_audio_only_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url.trim()) else {
        return false;
    };
    Path::new(parsed.path())
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            [
                "mp3", "m4a", "aac", "ogg", "oga", "opus", "flac", "wav", "weba",
            ]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

fn elapsed_ms(start: SystemTime, now: SystemTime) -> i32 {
    let ms = now.duration_since(start).unwrap_or_default().as_millis();
    i32::try_from(ms).unwrap_or(i32::MAX)
}

pub struct VrcLogMonitor {
    dependencies: MonitorDependencies,
    vrchat_dir: PathBuf,
    current: Option<PathBuf>,
    tails: HashMap<PathBuf, Tail>,
    tail_epoch: u64,
    partial: Vec<u8>,
    discarding_long_line: bool,
    read_buffer: Vec<u8>,
    last_scan: Option<SystemTime>,
    last_opening: Option<(String, SystemTime)>,
    active: Option<(String, SystemTime)>,
    has_playback_path: bool,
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
    pub fn new(dependencies: MonitorDependencies, vrchat_dir: PathBuf) -> VrcLogMonitor {
        VrcLogMonitor {
            dependencies,
            vrchat_dir,
            current: None,
            tails: HashMap::new(),
            tail_epoch: 0,
            partial: Vec::new(),
            discarding_long_line: false,
            read_buffer: Vec::new(),
            last_scan: None,
            last_opening: None,
            active: None,
            has_playback_path: false,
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

    pub fn vrchat_dir(&self) -> &Path {
        &self.vrchat_dir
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
        self.dependencies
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
        let Some(hint) = &self.dependencies.og_hint else {
            return;
        };
        let (source, request_id) = if local::is_play_url(url) {
            (
                self.dependencies
                    .local
                    .as_ref()
                    .and_then(|plays| plays.source(url)),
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
            self.dependencies.log.line(&format!(
                "[vrclog] playback confirmed, failure hint cleared url={}",
                redact_url(&source)
            ));
        }
        if hint.clear_unity_route(&source, request_id.as_deref()) {
            self.dependencies.log.line(&format!(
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
        self.dependencies
            .stats
            .as_ref()?
            .playback
            .source_for_path(parsed.path())
    }

    fn confirm_playback(&self, url: &str) {
        if let Some(stats) = &self.dependencies.stats {
            stats.playback.reset_video_failure(&self.canonical(url));
        }
        if local::is_play_url(url) {
            if let Some(plays) = &self.dependencies.local {
                plays.confirmed(url);
            }
            return;
        }
        if let Some(plays) = &self.dependencies.local {
            plays.played_elsewhere();
        }
        let Some(gate) = &self.dependencies.health else {
            return;
        };
        if !self.is_attributed(url) {
            return;
        }
        if gate.record_playback_confirmed() == Transition::Closed {
            self.dependencies.console.resolver_restored();
            self.dependencies.console.log_success(
                Component::VrcLog,
                "resolver restored -- mesh resolving re-enabled",
            );
        }
    }

    fn setup_hint_due(&mut self, now: SystemTime) -> bool {
        let Some(probe) = &self.dependencies.setup else {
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
                .dependencies
                .wrapper_missing
                .as_ref()
                .is_some_and(|check| !check())
        {
            self.wrapper_hint_shown = false;
        }
    }
}

mod non_avpro;
mod playback;
mod recovery;
mod stall;
mod startup;
mod tail;
mod unity_route;
mod untrusted_url;
