mod notices;
pub use notices::Notice;
mod presentation;
pub use presentation::{
    ADULT_CONTENT_DISABLED_SENTENCE, NATIVE_FALLBACK_SENTENCE, VideoStatus, connection_duration,
    fallback_sentence,
};

use std::io::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Component {
    Mesh,
    Ipc,
    Hosts,
    Patch,
    Wrapper,
    Heartbeat,
    Relay,
    Terminal,
    Codec,
    Report,
    Update,
    VrcLog,
    YtDlp,
    Shutdown,
}

impl Component {
    pub fn tag(self) -> &'static str {
        match self {
            Component::Mesh => "[mesh]",
            Component::Ipc => "[ipc]",
            Component::Hosts => "[hosts]",
            Component::Patch => "[patch]",
            Component::Wrapper => "[wrapper]",
            Component::Heartbeat => "[heartbeat]",
            Component::Relay => "[relay]",
            Component::Terminal => "[terminal]",
            Component::Codec => "[codec]",
            Component::Report => "[report]",
            Component::Update => "[update]",
            Component::VrcLog => "[vrclog]",
            Component::YtDlp => "[yt-dlp]",
            Component::Shutdown => "[shutdown]",
        }
    }

    pub fn color(self) -> Color {
        match self {
            Component::Mesh => Color::DarkCyan,
            Component::Ipc
            | Component::Hosts
            | Component::Wrapper
            | Component::Heartbeat
            | Component::Report
            | Component::VrcLog => Color::DarkGray,
            Component::Shutdown => Color::DarkRed,
            Component::Patch
            | Component::Relay
            | Component::Terminal
            | Component::Codec
            | Component::Update
            | Component::YtDlp => Color::Gray,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveStatus {
    Resolved,
    Local,
    Fallback,
    Failed,
    Unexpected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    DarkCyan,
    DarkGray,
    DarkRed,
    Gray,
    Green,
    Yellow,
    Red,
    White,
}

impl Color {
    pub fn sgr(self) -> &'static str {
        match self {
            Color::DarkCyan => "\x1b[36m",
            Color::DarkGray => "\x1b[90m",
            Color::DarkRed => "\x1b[31m",
            Color::Gray => "\x1b[37m",
            Color::Green => "\x1b[92m",
            Color::Yellow => "\x1b[93m",
            Color::Red => "\x1b[91m",
            Color::White => "\x1b[97m",
        }
    }
}

const RESET: &str = "\x1b[0m";
const HOST_WIDTH: usize = 28;
const PLAYER_WIDTH: usize = 14;
const OUTCOME_WIDTH: usize = 9;
const DIVIDER: &str = "============================================================";
const SUBDIVIDER: &str = "------------------------------------------------------------";

pub trait Overlay: Send {
    fn clear(&mut self, output: &mut dyn Write) -> io::Result<()>;
    fn render(&mut self, output: &mut dyn Write) -> io::Result<()>;
}

pub type Clock = fn() -> String;

pub fn local_clock() -> String {
    let (height, minutes, seconds) = crate::windows::local_hour_minute_second();
    format!("{height:02}:{minutes:02}:{seconds:02}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    pub color: bool,
    pub unicode: bool,
}

impl Style {
    pub fn plain() -> Style {
        Style {
            color: false,
            unicode: false,
        }
    }

    pub fn detect(redirected: bool, no_color: Option<&str>, ascii_terminal: Option<&str>) -> Style {
        if redirected {
            return Style::plain();
        }
        let ascii =
            ascii_terminal.is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
        Style {
            color: no_color.is_none_or(str::is_empty),
            unicode: !ascii,
        }
    }

    pub fn bullet(self) -> &'static str {
        if self.unicode { "\u{2022}" } else { "*" }
    }
}

#[derive(Clone)]
pub struct Console {
    inner: Arc<Mutex<State>>,
    style: Style,
    clock: Clock,
    width: fn() -> Option<usize>,
}

struct State {
    output: Box<dyn Write + Send>,
    overlay: Option<(u64, Box<dyn Overlay>)>,
    tee: Option<crate::log::Log>,
    next_id: u64,
}

pub struct OverlayGuard {
    console: Console,
    id: u64,
}

impl Drop for OverlayGuard {
    fn drop(&mut self) {
        let mut state = self.console.state();
        if state.overlay.as_ref().is_some_and(|(id, _)| *id == self.id) {
            clear_overlay(&mut state);
            state.overlay = None;
        }
    }
}

impl Console {
    pub fn new(output: Box<dyn Write + Send>, style: Style, clock: Clock) -> Console {
        Console {
            inner: Arc::new(Mutex::new(State {
                output,
                overlay: None,
                tee: None,
                next_id: 1,
            })),
            style,
            clock,
            width: || None,
        }
    }

    pub fn stdout() -> Console {
        use std::io::IsTerminal;
        let redirected = !io::stdout().is_terminal();
        let no_color = std::env::var("NO_COLOR").ok();
        let ascii = crate::legacy::env_with_fallback("ASCII_TERMINAL");
        Console::new(
            Box::new(io::stdout()),
            Style::detect(redirected, no_color.as_deref(), ascii.as_deref()),
            local_clock,
        )
        .with_width(crate::windows::console_width)
    }

    pub fn sink() -> Console {
        Console::new(Box::new(io::sink()), Style::plain(), local_clock)
    }

    pub fn with_width(mut self, width: fn() -> Option<usize>) -> Self {
        self.width = width;
        self
    }

    pub fn style(&self) -> Style {
        self.style
    }

    pub fn use_overlay(&self, overlay: Box<dyn Overlay>) -> OverlayGuard {
        let mut state = self.state();
        clear_overlay(&mut state);
        let id = state.next_id;
        state.next_id += 1;
        state.overlay = Some((id, overlay));
        render_overlay(&mut state);
        drop(state);
        OverlayGuard {
            console: self.clone(),
            id,
        }
    }

    pub fn with_lock<Returned>(
        &self,
        callback: impl FnOnce(&mut dyn Write) -> Returned,
    ) -> Returned {
        let mut state = self.state();
        callback(&mut *state.output)
    }

    pub fn tee_to(&self, log: crate::log::Log) {
        self.state().tee = Some(log);
    }

    pub fn with_overlay_cleared<Returned>(
        &self,
        callback: impl FnOnce(&mut dyn Write) -> Returned,
    ) -> Returned {
        let mut state = self.state();
        clear_overlay(&mut state);
        let result = callback(&mut *state.output);
        let _ = state.output.flush();
        render_overlay(&mut state);
        drop(state);
        result
    }

    pub fn refresh_overlay(&self) {
        let mut state = self.state();
        render_overlay(&mut state);
    }

    pub fn resolve_outcome(&self, outcome: &Outcome<'_>) {
        let (_, line) = resolve_outcome_line("*", outcome);
        self.log_stamped(&line);
        match outcome.status {
            ResolveStatus::Resolved | ResolveStatus::Local => {
                self.video(
                    VideoStatus::Playing,
                    outcome.host,
                    &presentation::playing_sentence(outcome),
                );
            }
            _ => self.skipped(
                outcome.host,
                outcome.reason.unwrap_or_default(),
                outcome.public_message,
            ),
        }
    }

    pub fn playback_error(&self, host: &str, error: &PlaybackError) {
        let Some(message) = error.message() else {
            return;
        };
        self.log_stamped(&format!(
            "* [relay][warn] {} -- {message}",
            truncate_pad(host, HOST_WIDTH)
        ));
        let sentence = if message.starts_with("playback error:") {
            "A request to the server failed."
        } else {
            &message
        };
        self.video(VideoStatus::Problem, host, sentence);
    }

    pub fn wrapper_fallback(&self, host: &str, reason: &str, elapsed_ms: u64) {
        let line = format!(
            "{} [wrapper] !!  {:<OUTCOME_WIDTH$} {}       {reason}   elapsed={elapsed_ms}ms",
            self.style.bullet(),
            "fallback",
            truncate_pad(host, HOST_WIDTH)
        );
        self.log_stamped(&line);
    }

    pub fn banner(&self, banner: &Banner<'_>) {
        let mut state = self.state();
        for (_, line) in banner_lines(banner) {
            if let Some(log) = &state.tee {
                log.line(&line);
            }
        }
        let tee = state.tee.take();
        raw(
            &mut state,
            self.style,
            Color::White,
            &format!("VRCResolver {}", banner.version),
        );
        raw(
            &mut state,
            self.style,
            Color::DarkGray,
            "Type help for commands.",
        );
        raw(
            &mut state,
            self.style,
            Color::DarkGray,
            "Support: https://vrcresolver.com/supporters",
        );
        if banner.development {
            raw(
                &mut state,
                self.style,
                Color::DarkGray,
                "Debug build: timings and relay detail go to the log.",
            );
        }
        raw(&mut state, self.style, Color::Gray, "");
        state.tee = tee;
    }

    pub fn phase_divider(&self, label: &str) {
        self.log_stamped(&phase_divider_line(label));
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn raw(state: &mut State, style: Style, color: Color, text: &str) {
    if let Some(log) = &state.tee {
        log.line(text);
    }
    clear_overlay(state);
    let _ = if style.color {
        writeln!(state.output, "{}{text}{RESET}", color.sgr())
    } else {
        writeln!(state.output, "{text}")
    };
    let _ = state.output.flush();
    render_overlay(state);
}

fn clear_overlay(state: &mut State) {
    let State {
        output, overlay, ..
    } = state;
    if let Some((_, shown)) = overlay
        && shown.clear(&mut **output).is_err()
    {
        *overlay = None;
    }
}

fn render_overlay(state: &mut State) {
    let State {
        output, overlay, ..
    } = state;
    if let Some((_, shown)) = overlay
        && shown.render(&mut **output).is_err()
    {
        *overlay = None;
    }
}

pub struct Outcome<'text> {
    pub host: &'text str,
    pub height: Option<i32>,
    pub player: &'text str,
    pub status: ResolveStatus,
    pub via_cache: bool,
    pub via_lh_yt: bool,
    pub elapsed: Duration,
    pub reason: Option<&'text str>,
    pub public_message: Option<&'text str>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PlaybackError {
    Proxy(String),
    Unknown(String),
    Unreachable,
    Timeout,
}

impl PlaybackError {
    pub fn proxy(reason: &str) -> Self {
        let clean = crate::logutil::playback_reason(reason);
        if clean == reason {
            Self::Proxy(clean)
        } else {
            Self::Unknown(clean)
        }
    }

    pub fn message(&self) -> Option<String> {
        let sentence = match self {
            Self::Unknown(reason) => {
                return Some(format!(
                    "playback error: {}",
                    crate::logutil::playback_reason(reason)
                ));
            }
            Self::Unreachable => "Couldn't reach the server.",
            Self::Timeout => "The server took too long to answer.",
            Self::Proxy(reason) => match reason.as_str() {
                "unknown_stream" => "The server no longer has this stream.",
                "stream_recreate_required" => "The server asked to restart the stream.",
                "rate_limited" => "The server is rate-limiting this stream.",
                "upstream_failed" => "The video site returned an error to the server.",
                "temporarily_unavailable" => "The server is busy or restarting.",
                "upstream_timeout" => "The video site took too long to answer the server.",
                "access_denied" => "The video site refused the server's request.",
                "request_failed" => "A request to the server failed.",
                "invalid_range" => return None,
                _ => {
                    return Some(format!(
                        "playback error: {}",
                        crate::logutil::playback_reason(reason)
                    ));
                }
            },
        };
        Some(sentence.to_owned())
    }
}

pub fn resolve_outcome_line(bullet: &str, outcome: &Outcome<'_>) -> (Color, String) {
    let (color, token, word) = match outcome.status {
        ResolveStatus::Resolved => (
            Color::Green,
            "OK",
            if outcome.via_cache {
                "cached"
            } else {
                "resolved"
            },
        ),
        ResolveStatus::Local => (Color::Green, "OK", "local"),
        ResolveStatus::Fallback => (Color::Yellow, "!!", "fallback"),
        ResolveStatus::Failed => (Color::Red, "XX", "failed"),
        ResolveStatus::Unexpected => (Color::DarkGray, "??", "unknown"),
    };
    let yt = if outcome.via_lh_yt { " [yt]" } else { "     " };
    let reason = outcome
        .reason
        .filter(|text| !text.is_empty())
        .map(|text| format!("   {text}"))
        .unwrap_or_default();
    let mut line = format!(
        "{bullet} [resolve] {token}  {word:<OUTCOME_WIDTH$} {}{yt}  {}  {:>6}{reason}",
        truncate_pad(outcome.host, HOST_WIDTH),
        truncate_pad(outcome.player, PLAYER_WIDTH),
        format_elapsed(outcome.elapsed)
    );
    let message = crate::logutil::public_message(outcome.public_message.unwrap_or_default());
    if !message.is_empty() {
        line.push_str(" -- ");
        line.push_str(&message);
    }
    (color, line)
}

pub struct Banner<'text> {
    pub version: &'text str,
    pub channel: Option<&'text str>,
    pub sha: &'text str,
    pub build_time: &'text str,
    pub development: bool,
    pub paths: &'text [(&'text str, String)],
}

pub fn banner_lines(banner: &Banner<'_>) -> Vec<(Color, String)> {
    let channel = banner
        .channel
        .map(|text| format!(" ({text})"))
        .unwrap_or_default();
    let mut lines = vec![
        (Color::DarkGray, DIVIDER.to_owned()),
        (
            Color::White,
            format!("  VRCResolver {}{channel}", banner.version),
        ),
        (Color::Gray, "  local video relay for VRChat".to_owned()),
        (
            Color::Gray,
            format!("  sha {}  built {}", banner.sha, banner.build_time),
        ),
    ];
    if banner.development {
        lines.push((
            Color::Yellow,
            "  debug: on (relay trace and hitch warnings here, timings and perf numbers in the log)"
                .to_owned(),
        ));
    }
    lines.push((Color::DarkGray, SUBDIVIDER.to_owned()));
    let width = banner
        .paths
        .iter()
        .map(|(line, _)| line.chars().count())
        .max()
        .unwrap_or(0)
        + 2;
    for (label, value) in banner.paths {
        lines.push((
            Color::Gray,
            format!("  {:<width$} {value}", format!("{label}:")),
        ));
    }
    lines.push((Color::DarkGray, DIVIDER.to_owned()));
    lines.push((Color::Gray, String::new()));
    lines
}

pub fn phase_divider_line(label: &str) -> String {
    let body = format!(" {label} ");
    let pad = 60usize.saturating_sub(body.chars().count());
    let left = pad / 2;
    format!("{}{body}{}", "-".repeat(left), "-".repeat(pad - left))
}

pub fn truncate_pad(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len > width {
        if width >= 4 {
            let head: String = text.chars().take(width - 2).collect();
            format!("{head}..")
        } else {
            text.chars().take(width).collect()
        }
    } else {
        format!("{text:<width$}")
    }
}

pub fn format_elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs_f64();
    if seconds < 60.0 {
        return format!("{seconds:.1}s");
    }
    let total = duration.as_secs();
    format!("{}m{}s", total / 60, total % 60)
}
