use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite};
use vrcr_shared::budget;
use vrcr_shared::fallback_binary;
use vrcr_shared::first_party::FirstPartyPolicy;
use vrcr_shared::logutil::bare_host;
use vrcr_shared::paths::AppPaths;
use vrcr_shared::profile;
use vrcr_shared::relay;
use vrcr_shared::source_url;
use vrcr_shared::trust_gateway;
use vrcr_shared::url_guard;
use vrcr_shared::wire::{self, Player, ResolveResponse, WrapperEventNotify, action, og_reason};
use vrcr_shared::wrapper_identity::{self, WrapperKind};

use crate::log::{self, ShimLog};
use crate::og;
use crate::pipe::{self, ConnectError};

pub struct ShimConfig {
    pub pipe_name: String,
    pub state_root: PathBuf,
    pub executable_directory: PathBuf,
    pub vrc_tools_dir: Option<PathBuf>,
    pub log_path: Option<PathBuf>,
    pub version: String,
}

impl ShimConfig {
    pub fn from_env(version: &str) -> Self {
        let paths = AppPaths::from_env();
        let executable_directory = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(PathBuf::from))
            .unwrap_or_default();
        Self {
            pipe_name: wire::PIPE_NAME.to_owned(),
            state_root: paths.state_root(),
            executable_directory,
            vrc_tools_dir: paths.vrc_tools_dir(None),
            log_path: Some(paths.logs_dir().join(log::LOG_FILE)),
            version: version.to_owned(),
        }
    }
}

pub struct PipeOutcome {
    pub url: Option<String>,
    pub fallback_reason: Option<&'static str>,
    pub public_message: Option<String>,
}

impl PipeOutcome {
    fn failed(reason: &'static str) -> Self {
        Self {
            url: None,
            fallback_reason: Some(reason),
            public_message: None,
        }
    }
}

struct ReAsk<'a> {
    url: &'a str,
    player: Player,
    format_argument: Option<&'a str>,
}

pub struct Shim {
    config: ShimConfig,
    policy: FirstPartyPolicy,
    log: ShimLog,
    clock: Instant,
    pipe_unavailable: bool,
    server_retry_at_ms: Option<i64>,
    server_fallback_reason: Option<String>,
    last_request_id: Option<String>,
    stdout: Box<dyn Write + Send>,
    stderr: Box<dyn Write + Send>,
}

fn id8(id: &str) -> &str {
    id.char_indices().nth(8).map_or(id, |(cut, _)| &id[..cut])
}

fn ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn re_ask_allowed(reason: &str) -> bool {
    matches!(
        reason,
        og_reason::PIPE_CONNECT_FAILED | og_reason::PIPE_RESOLVE_FAILED
    )
}

impl Shim {
    pub fn new(
        config: ShimConfig,
        stdout: Box<dyn Write + Send>,
        stderr: Box<dyn Write + Send>,
    ) -> Self {
        let rid = profile::new_request_id()[..8].to_owned();
        let log = ShimLog::new(config.log_path.clone(), rid);
        Self {
            config,
            policy: FirstPartyPolicy::default(),
            log,
            clock: Instant::now(),
            pipe_unavailable: false,
            server_retry_at_ms: None,
            server_fallback_reason: None,
            last_request_id: None,
            stdout,
            stderr,
        }
    }

    fn elapsed_ms(&self) -> i64 {
        ms(self.clock.elapsed())
    }

    fn log(&mut self, message: &str) {
        self.log.line(message);
    }

    pub async fn run(&mut self, arguments: &[String]) -> i32 {
        let url = log::extract_url(arguments).to_owned();
        let format_argument = profile::dash_f_value(arguments).map(str::to_owned);
        let player = profile::infer_player(format_argument.as_deref());
        let banner = log::start_banner(&log::StartInformation {
            pid: std::process::id(),
            version: &self.config.version,
            arguments,
            url: &url,
            player: player.as_str(),
            format_argument: format_argument.as_deref(),
        });
        self.log(&banner);
        let (exit, outcome) = if url.is_empty() {
            self.log("no URL in argv -- exec og fallback (diagnostic invocation)");
            let elapsed = self.elapsed_ms();
            self.notify_og_fallback(None, og_reason::NO_URL_DIAGNOSTIC, elapsed, None)
                .await;
            (
                self.exec_fallback(arguments, None, None, false).await,
                "no-url-fallback",
            )
        } else if self.policy.is_playback_proxy_url(&url) {
            self.first_party_playback(&url, player, format_argument.as_deref())
                .await
        } else {
            self.resolve_or_fall_back(arguments, &url, player, format_argument.as_deref())
                .await
        };
        let elapsed = self.elapsed_ms();
        self.log(&format!(
            "END exit={exit} outcome={outcome} elapsed_ms={elapsed}"
        ));
        exit
    }

    async fn resolve_or_fall_back(
        &mut self,
        arguments: &[String],
        url: &str,
        player: Player,
        format_argument: Option<&str>,
    ) -> (i32, &'static str) {
        let result = self
            .resolve_over_pipe(url, player, format_argument, None, false)
            .await;
        if let Some(resolved) = result.url.filter(|url| !url.is_empty()) {
            let emitted = self.wrap_for_gateway(&resolved, false);
            self.write_url(&emitted);
            let wrapped = emitted != resolved;
            self.log(&format!(
                "emitted resolved URL to stdout host={} bytes={} trust_gateway={}",
                bare_host(&emitted),
                emitted.len(),
                if wrapped { "wrapped" } else { "passthrough" }
            ));
            return (
                0,
                if wrapped {
                    "pipe-resolved-wrapped"
                } else {
                    "pipe-resolved"
                },
            );
        }
        let reason = result
            .fallback_reason
            .unwrap_or(og_reason::PIPE_RESOLVE_FAILED);
        self.fall_back(
            arguments,
            url,
            player,
            format_argument,
            reason,
            result.public_message,
        )
        .await
    }

    async fn first_party_playback(
        &mut self,
        url: &str,
        player: Player,
        format_argument: Option<&str>,
    ) -> (i32, &'static str) {
        let result = self
            .resolve_over_pipe(url, player, format_argument, None, false)
            .await;
        let checked = result
            .url
            .as_deref()
            .filter(|url| !url.is_empty())
            .map(str::to_owned);
        let target = if let Some(resolved) = checked {
            resolved
        } else {
            self.log(&format!(
                "first-party playback URL kept as is reason={}",
                result
                    .fallback_reason
                    .unwrap_or(og_reason::PIPE_RESOLVE_FAILED)
            ));
            url.to_owned()
        };
        let emitted = self.wrap_for_gateway(&target, true);
        self.write_url(&emitted);
        let wrapped = emitted != target;
        self.log(&format!(
            "direct first-party playback URL host={} emitted-host={} bytes={} trust_gateway={}",
            bare_host(url),
            bare_host(&emitted),
            emitted.len(),
            if wrapped { "wrapped" } else { "passthrough" }
        ));
        (
            0,
            if wrapped {
                "direct-first-party-playback-wrapped"
            } else {
                "direct-first-party-playback"
            },
        )
    }

    async fn fall_back(
        &mut self,
        arguments: &[String],
        url: &str,
        player: Player,
        format_argument: Option<&str>,
        reason: &'static str,
        public_message: Option<String>,
    ) -> (i32, &'static str) {
        if self.server_fallback_reason.is_none() {
            self.server_fallback_reason = Some(reason.to_owned());
        }
        if !matches!(
            reason,
            og_reason::AVPRO_INCOMPATIBLE | og_reason::RESOLVED_URL_REJECTED
        ) {
            let elapsed = self.elapsed_ms();
            self.notify_og_fallback(Some(url), reason, elapsed, public_message)
                .await;
        }
        if source_url::is_direct_media(url) && url_guard::is_safe_to_emit(Some(url)) {
            self.write_url(url);
            self.log(&format!(
                "FALLBACK direct media: emitted source URL host={} reason={reason}",
                bare_host(url)
            ));
            return (0, "direct-media-fallback");
        }
        let re_ask = ReAsk {
            url,
            player,
            format_argument,
        };
        let allowed = re_ask_allowed(reason);
        if !allowed {
            self.log(&format!("FALLBACK og result is final reason={reason}"));
        }
        let outcome = if reason == og_reason::SERVER_FALLBACK_NATIVE {
            "server-fallback-og"
        } else {
            "pipe-failed-og-fallback"
        };
        (
            self.exec_fallback(arguments, Some(url), allowed.then_some(&re_ask), true)
                .await,
            outcome,
        )
    }

    pub async fn resolve_over_pipe(
        &mut self,
        url: &str,
        player: Player,
        format_argument: Option<&str>,
        deadline: Option<Duration>,
        skip_native_hint: bool,
    ) -> PipeOutcome {
        let started = Instant::now();
        let total_ms = ms(deadline.unwrap_or(budget::TOTAL));
        let mut request = profile::wrapper_request(
            profile::new_request_id(),
            url,
            player,
            format_argument,
            skip_native_hint,
        );
        self.last_request_id = Some(request.id.clone());
        let endpoint_dirs = self.tcp_endpoint_dirs();
        let mut retries = 0;
        let mut stream = loop {
            match pipe::connect_with_tcp_fallback(
                &self.config.pipe_name,
                &endpoint_dirs,
                pipe::CONNECT_TIMEOUT,
            )
            .await
            {
                Ok(pipe_client) => {
                    self.pipe_unavailable = false;
                    let elapsed = ms(started.elapsed());
                    if retries == 0 {
                        self.log(&format!("pipe connect OK elapsed_ms={elapsed}"));
                    } else {
                        self.log(&format!(
                            "pipe reconnect OK retry={retries} elapsed_ms={elapsed}"
                        ));
                    }
                    break pipe_client;
                }
                Err(error) => {
                    let elapsed = ms(started.elapsed());
                    self.log(&match &error {
                        ConnectError::TimedOut => {
                            format!(
                                "pipe connect TIMED OUT after {elapsed} ms (watchdog not running?)"
                            )
                        }
                        ConnectError::NotFound => {
                            "pipe connect ENOENT (watchdog not running)".to_owned()
                        }
                        ConnectError::Other(error) => format!("pipe connect failed: {error:?}"),
                    });
                    if retries == 0
                        && matches!(error, ConnectError::TimedOut)
                        && total_ms - elapsed > 2000
                        && !self.policy.is_playback_proxy_url(url)
                    {
                        retries += 1;
                        self.log("pipe connect retry in 750 ms");
                        tokio::time::sleep(Duration::from_millis(750)).await;
                        continue;
                    }
                    self.pipe_unavailable = true;
                    return PipeOutcome::failed(og_reason::PIPE_CONNECT_FAILED);
                }
            }
        };
        let remaining = total_ms - ms(started.elapsed());
        if remaining <= 0 {
            let elapsed = ms(started.elapsed());
            self.log(&format!(
                "resolve budget exhausted before attempt elapsed_ms={elapsed}"
            ));
            return PipeOutcome::failed(og_reason::PIPE_RESOLVE_FAILED);
        }
        let attempt = Duration::from_millis(u64::try_from(remaining).unwrap_or(0));
        let wrapper_deadline = (total_ms - ms(started.elapsed()) - 1000).max(0);
        request.wrapper_deadline_ms = Some(i32::try_from(wrapper_deadline).unwrap_or(i32::MAX));
        let exchange = self.exchange(&mut stream, &request, player, total_ms, started);
        let result = match tokio::time::timeout(attempt, exchange).await {
            Ok(outcome) => outcome,
            Err(_) => {
                self.log(&format!(
                    "pipe read TIMED OUT after {} ms (no terminal frame within {total_ms} ms)",
                    ms(started.elapsed())
                ));
                PipeOutcome::failed(og_reason::PIPE_RESOLVE_FAILED)
            }
        };
        drop(stream);
        if let Some(resolved) = result.url.as_deref()
            && let Some(reason) = fallback::rejected_reason(resolved, player)
        {
            self.log(&format!(
                "resolved URL rejected host={} reason={reason}",
                bare_host(resolved)
            ));
            let frame = WrapperEventNotify {
                resolved_url: Some(resolved.to_owned()),
                request_id: Some(request.id),
                ..self.fallback_notice(Some(url), reason, self.elapsed_ms(), None)
            };
            self.send_notify(&frame).await;
            return PipeOutcome::failed(reason);
        }
        result
    }

    async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        stream: &mut S,
        request: &wire::ResolveRequest,
        player: Player,
        total_ms: i64,
        started: Instant,
    ) -> PipeOutcome {
        let payload = match wire::to_line(request) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.log(&format!("request serialize failed: {error}"));
                return PipeOutcome::failed(og_reason::PIPE_RESOLVE_FAILED);
            }
        };
        let send_started = Instant::now();
        if let Err(error) = pipe::send_frame(stream, &payload).await {
            self.log(&format!("pipe write failed: {:?}: {error}", error.kind()));
            return PipeOutcome::failed(og_reason::PIPE_RESOLVE_FAILED);
        }
        self.log(&format!(
            "request sent id={} bytes={} player={} wrapper_deadline_ms={} elapsed_ms={}",
            id8(&request.id),
            payload.len() - 1,
            player.as_str(),
            request.wrapper_deadline_ms.unwrap_or(0),
            ms(send_started.elapsed())
        ));
        let request_sent = Instant::now();
        let read_started = Instant::now();
        let line = match pipe::read_line(stream).await {
            Ok(Some(line)) => line,
            Ok(None) => {
                self.log(&format!(
                    "pipe returned empty response after {} ms",
                    ms(read_started.elapsed())
                ));
                return PipeOutcome::failed(og_reason::PIPE_RESOLVE_FAILED);
            }
            Err(error) => {
                self.log(&format!("pipe read failed: {:?}: {error}", error.kind()));
                return PipeOutcome::failed(og_reason::PIPE_RESOLVE_FAILED);
            }
        };
        self.log(&format!(
            "response received bytes={} elapsed_ms={}",
            line.len(),
            ms(read_started.elapsed())
        ));
        let response: ResolveResponse = match serde_json::from_str(&line) {
            Ok(resolve_response) => resolve_response,
            Err(error) => {
                self.log(&format!("response parse failed: {error}"));
                return PipeOutcome::failed(og_reason::PIPE_RESOLVE_FAILED);
            }
        };
        let rid = if response.id.is_empty() {
            "?"
        } else {
            id8(&response.id)
        }
        .to_owned();
        if response.action == action::RESOLVED
            && let Some(url) = response.url.filter(|url| !url.is_empty())
        {
            self.log(&format!(
                "response action=resolved id={rid} url-host={}",
                bare_host(&url)
            ));
            return PipeOutcome {
                url: Some(url),
                fallback_reason: None,
                public_message: None,
            };
        }
        if response.action == action::FALLBACK_NATIVE {
            self.server_retry_at_ms = response
                .retry_after_ms
                .map(|code| self.elapsed_ms() + i64::from(code));
            if !request.skip_native_hint.unwrap_or(false) {
                self.server_fallback_reason.clone_from(&response.reason);
            }
            self.log(&format!(
                "response action=fallback_native id={rid} reason={} retry_after_ms={} elapsed_ms_since_request_sent={} remaining_budget_ms={}",
                response.reason.as_deref().unwrap_or("?"),
                response.retry_after_ms.map_or_else(|| "-".to_owned(), |code| code.to_string()),
                ms(request_sent.elapsed()),
                total_ms - ms(started.elapsed())
            ));
            return PipeOutcome {
                url: None,
                fallback_reason: Some(og_reason::SERVER_FALLBACK_NATIVE),
                public_message: response.public_message,
            };
        }
        self.log(&format!("response action UNKNOWN: {}", response.action));
        PipeOutcome::failed(og_reason::PIPE_RESOLVE_FAILED)
    }

    fn tcp_endpoint_dirs(&self) -> Vec<PathBuf> {
        pipe::collect_endpoint_dirs(&[
            Some(self.config.executable_directory.as_path()),
            self.config.vrc_tools_dir.as_deref(),
            Some(self.config.state_root.as_path()),
        ])
    }

    async fn send_notify(&mut self, frame: &WrapperEventNotify) {
        if self.pipe_unavailable {
            return;
        }
        let Ok(line) = wire::to_line(frame) else {
            return;
        };
        let name = self.config.pipe_name.clone();
        let endpoint_dirs = self.tcp_endpoint_dirs();
        let _ = tokio::time::timeout(pipe::NOTIFY_TIMEOUT, async move {
            if let Ok(mut pipe_client) =
                pipe::connect_with_tcp_fallback(&name, &endpoint_dirs, pipe::NOTIFY_TIMEOUT).await
            {
                let _ = pipe::send_frame(&mut pipe_client, &line).await;
            }
        })
        .await;
    }

    pub async fn notify_og_fallback(
        &mut self,
        url: Option<&str>,
        reason: &str,
        elapsed_ms: i64,
        public_message: Option<String>,
    ) {
        let frame = self.fallback_notice(url, reason, elapsed_ms, public_message);
        self.send_notify(&frame).await;
    }

    fn fallback_notice(
        &self,
        url: Option<&str>,
        reason: &str,
        elapsed_ms: i64,
        public_message: Option<String>,
    ) -> WrapperEventNotify {
        WrapperEventNotify {
            action: action::OG_FALLBACK_NOTIFY.to_owned(),
            url: url.map(str::to_owned),
            reason: Some(reason.to_owned()),
            elapsed_ms,
            rid: Some(self.log.rid().to_owned()),
            public_message,
            ..WrapperEventNotify::default()
        }
    }

    fn wrap_for_gateway(&self, url: &str, probe: bool) -> String {
        trust_gateway::wrap_for_relay_session(
            &self.policy,
            &self.config.state_root,
            url,
            self.last_request_id.as_deref(),
            |port| !probe || relay::is_listening(port, relay::DEFAULT_PROBE_TIMEOUT),
        )
    }

    fn write_url(&mut self, url: &str) {
        let line = format!("{}\n", url.trim());
        let written = self
            .stdout
            .write_all(line.as_bytes())
            .and_then(|()| self.stdout.flush());
        if let Err(error) = written {
            self.log(&format!("stdout write failed: {:?}: {error}", error.kind()));
        }
    }
}

mod fallback;
#[cfg(test)]
mod tests;

pub use fallback::exec_og_without_runtime;
