use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use tokio::time::Instant;

use tokio::io::{AsyncRead, AsyncWrite};
use vrcr_shared::budget::retry;
use vrcr_shared::console::{Component, Console, Outcome, ResolveStatus};
use vrcr_shared::first_party::FirstPartyPolicy;
use vrcr_shared::log::Log;
use vrcr_shared::logutil::{bare_host, sanitize_for_console};
use vrcr_shared::native_fallback::NativeFallbackHosts;
use vrcr_shared::profile;
use vrcr_shared::source_url;
use vrcr_shared::wire::{
    self, DEFAULT_MAX_HEIGHT, Player, ResolveRequest, ResolveResponse, WrapperEventNotify, action,
    fallback, feedback, og_reason,
};

use super::framing::{self, correlation_id_suffix};
use super::{Feedback, Mesh, MeshResult, caller_opted_into_v2};
use crate::adult::AdultSwitch;
use crate::emitted::{EmittedUrls, Origin};
use crate::health::{self, HealthGate, Transition};
use crate::local::{self, Ask, Step};
use crate::og_hint::{self, OgFallbackHint};
use crate::resolve_cache::{Key, ResolveCache};
use crate::stats::Stats;

pub const PER_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
pub const WRAPPER_BUDGET_MINIMUM_MS: i32 = 1_000;
pub const FULL_WINDOW_BUDGET_MS: i32 = 20_000;
const WRAPPER_BUDGET_CEILING_MS: i32 = 90_000;
const WRAPPER_BUDGET_SAFETY_MARGIN_MS: i32 = 500;
pub const OG_FAILED_DETAIL_UNKNOWN: &str = "unknown";
pub const OG_FAILED_DETAILS: [&str; 5] = [
    "cf_403",
    "rate_limited",
    "sign_in_required",
    "content_not_found",
    OG_FAILED_DETAIL_UNKNOWN,
];

pub fn effective_budget_ms(wrapper_deadline_ms: i32) -> i32 {
    wrapper_deadline_ms
        .saturating_sub(WRAPPER_BUDGET_SAFETY_MARGIN_MS)
        .clamp(WRAPPER_BUDGET_MINIMUM_MS, WRAPPER_BUDGET_CEILING_MS)
}

pub fn is_healthy_outcome(
    fail_reason: Option<&str>,
    outcome: &str,
    server_reason: Option<&str>,
    budget_ms: i32,
) -> bool {
    let server_fallback = outcome == action::FALLBACK_NATIVE;
    let deadline_hit = fail_reason == Some(fallback::CLIENT_DEADLINE_EXCEEDED)
        || (server_fallback && server_reason == Some(fallback::CLIENT_DEADLINE_EXCEEDED));
    if deadline_hit {
        return budget_ms < FULL_WINDOW_BUDGET_MS;
    }
    fail_reason.is_none()
        && !(server_fallback
            && matches!(
                server_reason,
                Some(fallback::SERVER_UNREACHABLE | fallback::INTERNAL_ERROR)
            ))
}

pub fn is_og_block(reason: Option<&str>) -> bool {
    matches!(reason, Some("sign_in_required" | "cf_403" | "rate_limited"))
}

pub fn og_failed_detail_for(reason: Option<&str>) -> &'static str {
    reason
        .and_then(|text| {
            OG_FAILED_DETAILS
                .iter()
                .find(|detail| **detail == text)
                .copied()
        })
        .unwrap_or(OG_FAILED_DETAIL_UNKNOWN)
}

type Codecs = Arc<dyn Fn() -> Option<Vec<String>> + Send + Sync>;
type FallbackSink = Arc<dyn Fn(&ResolveRequest, &str) + Send + Sync>;
type PlaybackWarmSink = Arc<dyn Fn(&str) + Send + Sync>;

pub struct IpcBuilder<MeshClient: Mesh> {
    ipc: Ipc<MeshClient>,
}

impl<MeshClient: Mesh> IpcBuilder<MeshClient> {
    pub fn cache(mut self, cache: Arc<ResolveCache>) -> Self {
        self.ipc.cache = Some(cache);
        self
    }

    pub fn og_hint(mut self, hint: Arc<OgFallbackHint>) -> Self {
        self.ipc.hint = Some(hint);
        self
    }

    pub fn health(mut self, health: Arc<HealthGate>) -> Self {
        self.ipc.health = Some(health);
        self
    }

    pub fn stats(mut self, stats: Arc<Stats>) -> Self {
        self.ipc.stats = stats;
        self
    }

    pub fn verified_codecs(
        mut self,
        callback: impl Fn() -> Option<Vec<String>> + Send + Sync + 'static,
    ) -> Self {
        self.ipc.verified_codecs = Arc::new(callback);
        self
    }

    pub fn report_fallback(
        mut self,
        callback: impl Fn(&ResolveRequest, &str) + Send + Sync + 'static,
    ) -> Self {
        self.ipc.report_fallback = Arc::new(callback);
        self
    }

    pub fn local(mut self, step: Option<Arc<dyn Step>>) -> Self {
        self.ipc.local = step;
        self
    }

    pub fn emitted(mut self, emitted: Arc<EmittedUrls>) -> Self {
        self.ipc.emitted = Some(emitted);
        self
    }

    pub fn first_party(mut self, policy: Arc<RwLock<FirstPartyPolicy>>) -> Self {
        self.ipc.first_party = policy;
        self
    }

    pub fn native_fallback(mut self, hosts: Arc<RwLock<NativeFallbackHosts>>) -> Self {
        self.ipc.native_fallback = hosts;
        self
    }

    pub fn allow_adult(mut self, switch: AdultSwitch) -> Self {
        self.ipc.allow_adult = switch;
        self
    }

    pub fn on_resolved_playback(mut self, callback: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.ipc.warm_playback = Arc::new(callback);
        self
    }

    pub fn build(self) -> Arc<Ipc<MeshClient>> {
        Arc::new(self.ipc)
    }
}

pub struct Ipc<MeshClient: Mesh> {
    mesh: Arc<MeshClient>,
    console: Console,
    log: Log,
    cache: Option<Arc<ResolveCache>>,
    hint: Option<Arc<OgFallbackHint>>,
    health: Option<Arc<HealthGate>>,
    stats: Arc<Stats>,
    verified_codecs: Codecs,
    report_fallback: FallbackSink,
    local: Option<Arc<dyn Step>>,
    emitted: Option<Arc<EmittedUrls>>,
    first_party: Arc<RwLock<FirstPartyPolicy>>,
    native_fallback: Arc<RwLock<NativeFallbackHosts>>,
    allow_adult: AdultSwitch,
    warm_playback: PlaybackWarmSink,
}

enum Failure {
    Deadline,
    Internal,
}

impl Failure {
    fn reason(&self) -> &'static str {
        match self {
            Failure::Deadline => fallback::CLIENT_DEADLINE_EXCEEDED,
            Failure::Internal => fallback::INTERNAL_ERROR,
        }
    }
}

impl<MeshClient: Mesh> Ipc<MeshClient> {
    pub fn builder(mesh: Arc<MeshClient>, console: Console, log: Log) -> IpcBuilder<MeshClient> {
        IpcBuilder {
            ipc: Ipc {
                mesh,
                console,
                log,
                cache: None,
                hint: None,
                health: None,
                stats: Arc::new(Stats::default()),
                verified_codecs: Arc::new(|| None),
                report_fallback: Arc::new(|_, _| {}),
                local: None,
                emitted: None,
                first_party: Arc::new(RwLock::new(FirstPartyPolicy::default())),
                native_fallback: Arc::new(RwLock::new(NativeFallbackHosts::default())),
                allow_adult: AdultSwitch::default(),
                warm_playback: Arc::new(|_| {}),
            },
        }
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    pub async fn handle<Pipe: AsyncRead + AsyncWrite + Unpin>(&self, pipe: &mut Pipe) {
        let started = Instant::now();
        let ingress_id = format!("ipc-{}", uuid::Uuid::new_v4().simple());
        let line = match tokio::time::timeout(PER_REQUEST_TIMEOUT, framing::read_line(pipe)).await {
            Ok(Ok(line)) => line,
            Ok(Err(error)) => {
                self.ingress_failure(
                    &ingress_id,
                    started,
                    0,
                    &format!("read_{:?}", error.kind()),
                    "none",
                );
                return;
            }
            Err(_) => {
                self.ingress_failure(&ingress_id, started, 0, "read_timeout", "none");
                return;
            }
        };
        if line.truncated {
            self.ingress_failure(
                &ingress_id,
                started,
                framing::MAX_REQUEST_BYTES,
                "payload_limit",
                "fallback_native",
            );
            framing::write_fallback(pipe, "", fallback::INTERNAL_ERROR).await;
            return;
        }
        let text = line.text.unwrap_or_default();
        if !text.trim().is_empty() && framing::looks_like_wrapper_event(&text) {
            match serde_json::from_str::<WrapperEventNotify>(&text) {
                Ok(event_notify) => self.handle_wrapper_event(&event_notify),
                Err(error) => self.log.line(&format!(
                    "[wrapper][warn] wrapper event parse failed: {:?} line={} column={} bytes={}",
                    error.classify(),
                    error.line(),
                    error.column(),
                    text.len()
                )),
            }
            return;
        }
        let parsed = if text.trim().is_empty() {
            Ok(None)
        } else {
            serde_json::from_str::<Option<ResolveRequest>>(&text)
        };
        let request = match parsed {
            Ok(Some(request)) if !request.url.is_empty() => request,
            other => {
                let reason = match other {
                    Err(_) => "request_parse_failed",
                    Ok(Some(_)) => "url_missing",
                    Ok(None) => "request_empty",
                };
                self.ingress_failure(&ingress_id, started, text.len(), reason, "fallback_native");
                framing::write_fallback(pipe, "", fallback::INTERNAL_ERROR).await;
                return;
            }
        };
        self.resolve(pipe, request, started).await;
    }

    fn ingress_failure(&self, id: &str, started: Instant, bytes: usize, reason: &str, sent: &str) {
        self.console.log_write(Component::Ipc, &format!("resolve failed req={id} kind=resolve host=unknown status=unknown elapsed_ms={} bytes=0 read_bytes={bytes} retry=false sent={sent} reason={reason}", started.elapsed().as_millis()));
    }

    pub fn handle_wrapper_event(&self, event_notify: &WrapperEventNotify) {
        match event_notify.action.as_str() {
            action::WRAPPER_OG_FAILED => self.og_failed(event_notify),
            action::OG_FALLBACK_NOTIFY => self.og_fallback(event_notify),
            _ => {}
        }
    }

    fn og_fallback(&self, event_notify: &WrapperEventNotify) {
        let url = event_notify.url.as_deref().unwrap_or_default();
        let host = if url.is_empty() {
            "<no-url>".to_owned()
        } else {
            bare_host(url)
        };
        let reason = sanitize_for_console(event_notify.reason.as_deref().unwrap_or("?"), 32);
        if let Some(message) = event_notify
            .public_message
            .as_deref()
            .filter(|message| !message.is_empty())
        {
            self.console.skipped(&host, &reason, Some(message));
            self.console
                .log_warn(Component::Wrapper, &sanitize_for_console(message, 160));
        }
        self.console.wrapper_fallback(
            &host,
            &reason,
            u64::try_from(event_notify.elapsed_ms).unwrap_or(0),
        );
        self.log.line(&format!(
            "[wrapper] og_fallback_notify rid={} host={host} reason={reason} elapsed_ms={}",
            sanitize_for_console(event_notify.rid.as_deref().unwrap_or("?"), 16),
            event_notify.elapsed_ms
        ));
        if !url.is_empty()
            && matches!(
                event_notify.reason.as_deref(),
                Some(og_reason::RESOLVED_URL_REJECTED | og_reason::AVPRO_INCOMPATIBLE)
            )
        {
            let origin = event_notify
                .request_id
                .as_deref()
                .and_then(|id| self.emitted.as_deref()?.origin_by_id(id))
                .filter(|origin| origin.source_url == url);
            let correlation = origin.and_then(|origin| origin.correlation_id);
            let rejected = event_notify
                .resolved_url
                .as_deref()
                .filter(|resolved| !resolved.is_empty());
            if let Some(resolved) = rejected
                && let Some(cache) = &self.cache
            {
                cache.evict_rejected(url, resolved, correlation.as_deref());
            }
            self.mesh.send_playback_feedback(Feedback {
                url: rejected.unwrap_or(url).to_owned(),
                kind: feedback::RESOLVED_REJECTED,
                ms_since_open: 0,
                delivered_height: None,
                detail: event_notify.reason.clone(),
                correlation_id: correlation
                    .or_else(|| event_notify.request_id.clone())
                    .or_else(|| event_notify.rid.clone()),
                source_url: Some(url.to_owned()),
                signals: None,
            });
        }
    }

    fn og_failed(&self, event_notify: &WrapperEventNotify) {
        let url = event_notify.url.as_deref().unwrap_or_default();
        let host = if url.is_empty() {
            "<no-url>".to_owned()
        } else {
            bare_host(url)
        };
        let reason = sanitize_for_console(event_notify.reason.as_deref().unwrap_or("?"), 32);
        let mut evicted = 0;
        let mut newly_blocked = false;
        let mut hint_active = false;
        if !url.is_empty() {
            evicted = self
                .cache
                .as_deref()
                .map(|resolve_cache| resolve_cache.evict_by_url(url))
                .unwrap_or(0);
            if let Some(fallback_hint) = self.hint.as_deref() {
                if is_og_block(event_notify.reason.as_deref()) {
                    newly_blocked = fallback_hint.record_og_blocked(url);
                }
                hint_active = fallback_hint.should_prefer_og(url);
            }
        }
        if self
            .stats
            .playback
            .first_video_failure(url, SystemTime::now())
        {
            let message = if source_url::is_direct_media(url) {
                "yt-dlp couldn't read it, so VRChat will try the link directly."
            } else {
                "VRChat's own yt-dlp couldn't load it either."
            };
            self.console
                .video(vrcr_shared::console::VideoStatus::Failed, &host, message);
        }
        let suffix = match reason.as_str() {
            "content_not_found" => " (video unavailable upstream)",
            "cf_403" => " (403 blocked)",
            "rate_limited" => " (rate limited)",
            "sign_in_required" => " (auth gate)",
            _ => "",
        };
        self.console.log_warn(
            Component::Wrapper,
            &format!(
                "!! og also failed {host} reason={reason} exit={}{suffix}",
                event_notify.exit_code
            ),
        );
        if newly_blocked {
            self.console.log_warn(
                Component::Wrapper,
                &format!(
                    "VRChat's own resolver is blocked on this {host} link for {} min",
                    og_hint::OG_BLOCKED_TTL.as_secs() / 60
                ),
            );
        }
        self.log.line(&format!(
            "[wrapper] wrapper_og_failed rid={} host={host} reason={reason} exit={} elapsed_ms={} evicted={evicted} hint_active={}",
            sanitize_for_console(event_notify.rid.as_deref().unwrap_or("?"), 16),
            event_notify.exit_code,
            event_notify.elapsed_ms,
            if hint_active { "True" } else { "False" }
        ));
        if !url.is_empty() {
            self.mesh.send_playback_feedback(Feedback {
                url: url.to_owned(),
                kind: feedback::OG_FAILED,
                ms_since_open: 0,
                delivered_height: None,
                detail: Some(og_failed_detail_for(event_notify.reason.as_deref()).to_owned()),
                correlation_id: event_notify.rid.clone(),
                source_url: Some(url.to_owned()),
                signals: None,
            });
        }
    }

    pub(super) fn console_log_warn(&self, component: Component, message: &str) {
        self.console.log_warn(component, message);
    }

    #[cfg(windows)]
    pub fn serve(self: &Arc<Self>, pipe_name: &str) -> tokio::task::JoinHandle<()> {
        let me = std::sync::Arc::clone(self);
        let name = pipe_name.to_owned();
        tokio::spawn(async move { me.accept_loop(name).await })
    }

    #[cfg(windows)]
    async fn accept_loop(self: Arc<Self>, pipe_name: String) {
        let Some(sddl) = startup::pipe_security(super::pipe::current_user_sid(), &self.console)
        else {
            self.console.log_error(
                Component::Ipc,
                &format!(
                    "pipe {pipe_name} not started: no access rules for it, so VRChat's video player can't reach VRCResolver"
                ),
            );
            return;
        };
        let path = format!(r"\\.\pipe\{pipe_name}");
        let mut clients = tokio::task::JoinSet::new();
        let mut last_capacity_warning = None;
        let mut create_failures = startup::PipeFailures::default();
        let mut connect_failures = startup::PipeFailures::default();
        loop {
            let mut server = match super::pipe::create(&path, &sddl) {
                Ok(pipe_server) => pipe_server,
                Err(error) => {
                    if let Some(count) = create_failures.failed(Instant::now()) {
                        self.console
                            .log_warn(Component::Ipc, &startup::create_failure_line(count, &error));
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            let failed = create_failures.recovered();
            if failed > 0 {
                self.log.line(&format!(
                    "[ipc] pipe instance created again after {failed} failed tries"
                ));
            }
            if let Err(error) = server.connect().await {
                if let Some(count) = connect_failures.failed(Instant::now()) {
                    self.console.log_warn(
                        Component::Ipc,
                        &startup::connect_failure_line(count, &error),
                    );
                }
                tokio::time::sleep(startup::CONNECT_BACKOFF).await;
                continue;
            }
            let failed = connect_failures.recovered();
            if failed > 0 {
                self.log.line(&format!(
                    "[ipc] pipe accepted a client again after {failed} failed tries"
                ));
            }
            while clients.try_join_next().is_some() {}
            if clients.len() >= 128 {
                let result = server.disconnect();
                if should_warn_at_capacity(&mut last_capacity_warning, Instant::now()) {
                    let detail = match result {
                        Ok(()) => "connection closed".to_owned(),
                        Err(error) => format!("disconnect failed: {:?}", error.kind()),
                    };
                    self.log
                        .line(&format!("[ipc][warn] client limit reached (128); {detail}"));
                }
                continue;
            }
            let me = Arc::clone(&self);
            clients.spawn(async move {
                me.handle(&mut server).await;
                let _ = server.disconnect();
            });
        }
    }
}

pub(super) fn should_warn_at_capacity(last_warning: &mut Option<Instant>, now: Instant) -> bool {
    if last_warning
        .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(60))
    {
        return false;
    }
    *last_warning = Some(now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_limit_warning_resumes_after_one_minute() {
        let now = Instant::now();
        let mut last = None;
        assert!(should_warn_at_capacity(&mut last, now));
        assert!(!should_warn_at_capacity(&mut last, now));
        assert!(!should_warn_at_capacity(
            &mut last,
            now + Duration::from_secs(59)
        ));
        assert!(should_warn_at_capacity(
            &mut last,
            now + Duration::from_secs(60)
        ));
    }
}

fn remaining_ms(deadline: Instant) -> i64 {
    i64::try_from(
        deadline
            .saturating_duration_since(Instant::now())
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}

mod delivery;

mod native_fallback;

mod player_route;

mod resolution;

#[cfg(windows)]
mod startup;
