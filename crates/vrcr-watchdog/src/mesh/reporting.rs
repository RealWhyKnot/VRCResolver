use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex_lite::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};

use vrcr_shared::console::{Component, Console};
use vrcr_shared::legacy::env_with_fallback;
use vrcr_shared::wire::{Player, ResolveRequest, fallback};

pub const REPORT_URL: &str = "https://vrcresolver.com/api/report";
pub const MAX_PER_SESSION: u32 = 20;
pub const MIN_INTERVAL: Duration = Duration::from_secs(30);
pub const POST_TIMEOUT: Duration = Duration::from_secs(20);
pub const MAX_SUMMARY_CHARS: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportPayload {
    pub app_version: String,
    pub failure_kind: String,
    pub url_domain: String,
    pub player: String,
    pub stream_type: String,
    pub url_path_hash_short: String,
    pub video_id_hash_short: String,
    pub error_summary: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Machine {
    pub user_name: Option<String>,
    pub user_profile: Option<String>,
    pub machine_name: Option<String>,
}

impl Machine {
    pub fn from_env() -> Machine {
        let env_variable = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        Machine {
            user_name: env_variable("USERNAME").or_else(|| env_variable("USER")),
            user_profile: env_variable("USERPROFILE"),
            machine_name: env_variable("COMPUTERNAME").or_else(|| env_variable("HOSTNAME")),
        }
    }
}

pub type Post = Arc<dyn Fn(&ReportPayload) -> Result<u16, String> + Send + Sync>;

struct Patterns {
    ipv4: Regex,
    windows_path: Regex,
    unix_path: Regex,
    long_token: Regex,
    youtube_id: Regex,
}

impl Patterns {
    fn new() -> Patterns {
        let compile = |part: &str| {
            Regex::new(part).unwrap_or_else(|error| panic!("bad built-in pattern {part}: {error}"))
        };
        Patterns {
            ipv4: compile(r"\b\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\b"),
            windows_path: compile(r#"[A-Za-z]:\\[^\s"]+"#),
            unix_path: compile(r#"/(?:home|Users|root)/[^\s"]+"#),
            long_token: compile(r"[A-Za-z0-9+/=_\-]{20,}"),
            youtube_id: compile(r"(?:v=|/embed/|/v/|/live/|youtu\.be/)([A-Za-z0-9_-]{11})"),
        }
    }
}

#[derive(Default)]
struct Budget {
    sent: u32,
    last: Option<Instant>,
}

pub struct Reporter {
    enabled: bool,
    app_version: String,
    console: Console,
    machine: Machine,
    patterns: Patterns,
    budget: Mutex<Budget>,
    post: Post,
}

pub fn failure_kind(reason: &str) -> Option<&'static str> {
    match reason {
        fallback::ALL_CONFIGS_FAILED => Some("AllStrategiesFailed"),
        fallback::EXTRACTOR_UNSUPPORTED
        | fallback::INTERNAL_ERROR
        | fallback::UNITY_UNSUPPORTED_FORMAT => Some("Unknown"),
        fallback::WARP_DOWN => Some("NetworkError"),
        _ => None,
    }
}

pub fn hash_short(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    hex::encode(&Sha256::digest(text.as_bytes())[..6])
}

pub fn extract_domain(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some(host.strip_prefix("www.").map(str::to_owned).unwrap_or(host))
}

pub fn path_and_query(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return String::new();
    };
    match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_owned(),
    }
}

pub fn replace_ignore_ascii_case(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    let hay = text.to_ascii_lowercase();
    let pin = needle.to_ascii_lowercase();
    let mut output = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = hay[at..].find(&pin) {
        let start = at + found;
        output.push_str(&text[at..start]);
        output.push_str(with);
        at = start + pin.len();
    }
    output.push_str(&text[at..]);
    output
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

pub fn http_post(app_version: &str) -> Post {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(POST_TIMEOUT))
        .user_agent(format!("VRCResolver-Reporter/{app_version}"))
        .http_status_as_error(false)
        .build()
        .into();
    Arc::new(move |payload: &ReportPayload| {
        agent
            .post(REPORT_URL)
            .send_json(payload)
            .map(|response| response.status().as_u16())
            .map_err(|error| format!("send playback report: {error}"))
    })
}

impl Reporter {
    pub fn new(
        enabled: bool,
        app_version: &str,
        console: Console,
        machine: Machine,
        post: Post,
    ) -> Reporter {
        Reporter {
            enabled,
            app_version: app_version.to_owned(),
            console,
            machine,
            patterns: Patterns::new(),
            budget: Mutex::new(Budget::default()),
            post,
        }
    }

    pub fn from_env(app_version: &str, console: Console) -> Reporter {
        let enabled = env_with_fallback("ANONYMOUS_REPORTING").as_deref() == Some("1");
        if enabled {
            console.log_write(
                Component::Report,
                "anonymous failure reporting ON (VRCRESOLVER_ANONYMOUS_REPORTING=1)",
            );
        }
        Reporter::new(
            enabled,
            app_version,
            console,
            Machine::from_env(),
            http_post(app_version),
        )
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn report_fallback(
        self: &Arc<Self>,
        request: &ResolveRequest,
        reason: &str,
        error_summary: Option<&str>,
    ) {
        if !self.enabled || request.url.is_empty() {
            return;
        }
        let Some(kind) = failure_kind(reason) else {
            return;
        };
        if !self.take_slot(Instant::now()) {
            return;
        }
        let Some(payload) = self.build(request, kind, error_summary) else {
            return;
        };
        let me = Arc::clone(self);
        let job = move || me.send(&payload);
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(job);
            }
            Err(_) => {
                std::thread::spawn(job);
            }
        }
    }

    pub fn take_slot(&self, now: Instant) -> bool {
        let mut guard = self
            .budget
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.sent >= MAX_PER_SESSION {
            return false;
        }
        if guard
            .last
            .is_some_and(|last| now.duration_since(last) < MIN_INTERVAL)
        {
            return false;
        }
        guard.sent += 1;
        guard.last = Some(now);
        true
    }

    pub fn send(&self, payload: &ReportPayload) {
        match (self.post)(payload) {
            Ok(code) if (200..300).contains(&code) => {}
            Ok(code) => {
                self.console
                    .event(vrcr_shared::console::Notice::ReportRejected);
                self.console.log_warn(
                    Component::Report,
                    &format!("server rejected report: {code}"),
                )
            }
            Err(text) => {
                self.console
                    .event(vrcr_shared::console::Notice::ReportSendFailed);
                self.console
                    .log_warn(Component::Report, &format!("post failed: {text}"))
            }
        }
    }

    pub fn build(
        &self,
        request: &ResolveRequest,
        kind: &str,
        error_summary: Option<&str>,
    ) -> Option<ReportPayload> {
        let domain = extract_domain(&request.url).filter(|detail| !detail.is_empty())?;
        let player = if request.player == Some(Player::Unity) {
            Player::Unity
        } else {
            Player::AvPro
        };
        Some(ReportPayload {
            app_version: self.app_version.clone(),
            failure_kind: kind.to_owned(),
            url_domain: domain,
            player: player.as_str().to_owned(),
            stream_type: "vod".to_owned(),
            url_path_hash_short: hash_short(&path_and_query(&request.url)),
            video_id_hash_short: hash_short(&self.youtube_id(&request.url).unwrap_or_default()),
            error_summary: truncate_chars(
                &self.sanitize(error_summary.unwrap_or_default(), Some(&request.url)),
                MAX_SUMMARY_CHARS,
            ),
        })
    }

    pub fn youtube_id(&self, url: &str) -> Option<String> {
        self.patterns
            .youtube_id
            .captures(url)
            .and_then(|captures| captures.get(1))
            .map(|match_value| match_value.as_str().to_owned())
    }

    pub fn sanitize(&self, text: &str, original_url: Option<&str>) -> String {
        if text.is_empty() {
            return String::new();
        }
        let mut text = text.to_owned();
        if let Some(user) = self
            .machine
            .user_name
            .as_deref()
            .filter(|other_url| other_url.len() >= 3)
        {
            text = replace_ignore_ascii_case(&text, user, "<user>");
        }
        if let Some(profile) = self.machine.user_profile.as_deref() {
            text = replace_ignore_ascii_case(&text, profile, "%USERPROFILE%");
        }
        if let Some(url) = original_url.filter(|url| !url.is_empty()) {
            text = replace_ignore_ascii_case(&text, url, "<url>");
        }
        if let Some(machine) = self.machine.machine_name.as_deref() {
            text = replace_ignore_ascii_case(&text, machine, "<machine>");
        }
        let patterns = &self.patterns;
        let text = patterns.windows_path.replace_all(&text, "<path>");
        let text = patterns.unix_path.replace_all(&text, "<path>");
        let text = patterns.ipv4.replace_all(&text, "<ip>");
        patterns
            .long_token
            .replace_all(&text, "<token>")
            .into_owned()
    }
}
