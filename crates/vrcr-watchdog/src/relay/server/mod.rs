mod request;
mod resend;
mod validators;

use request::handle;

use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use futures_util::StreamExt;
use http::header::{ALLOW, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderValue, ORIGIN};
use http::{Method, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use vrcr_shared::console::{Component, Console};
use vrcr_shared::first_party::FirstPartyPolicy;
use vrcr_shared::log::Log;
use vrcr_shared::trust_gateway;

use super::activity::RelayActivity;
use super::headers::{self, content_length};
use super::hitch::{self, HitchDetector, TimingSample};
use super::hls;
use super::manifest::{self, ManifestSink};
use super::security;
use super::targets::{self, TargetResolver};
use super::upstream::{BodyStream, Upstream, UpstreamRequest, UpstreamResponse};
use crate::clock::Now;
use crate::local::store::Manifests;
use crate::stats::Stats;

pub const MAX_IN_FLIGHT: usize = 128;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_DOWNSTREAM_TIMEOUT: Duration = Duration::from_secs(3600);
const CONNECTION_FAILURE_WARN_INTERVAL: Duration = Duration::from_secs(5);

type Body = BoxBody<Bytes, io::Error>;

pub struct RelayConfig {
    pub port: u16,
    pub scheme: String,
    pub timeout: Option<Duration>,
    pub tls: Option<Arc<rustls::ServerConfig>>,
    pub verbose: bool,
}

impl RelayConfig {
    pub fn http(port: u16) -> RelayConfig {
        RelayConfig {
            port,
            scheme: "http".to_owned(),
            timeout: None,
            tls: None,
            verbose: false,
        }
    }
}

pub struct RelayDependencies {
    pub recovery: super::retry::Hooks,
    pub upstream: Arc<dyn Upstream>,
    pub policy: Arc<RwLock<FirstPartyPolicy>>,
    pub activity: Arc<RelayActivity>,
    pub hitch: Arc<HitchDetector>,
    pub stats: Arc<Stats>,
    pub manifests: Arc<Manifests>,
    pub now: Now,
    pub console: Console,
    pub log: Log,
}

pub struct RelayServer {
    inner: Arc<Inner>,
    local_addr: SocketAddr,
}

struct Inner {
    port: u16,
    scheme: String,
    header_deadline: Duration,
    idle_timeout: Duration,
    downstream_timeout: Duration,
    manifest_deadline: Duration,
    verbose: bool,
    tls: Option<TlsAcceptor>,
    dependencies: RelayDependencies,
    targets: TargetResolver,
    live_playlists: super::live::history::History,
    validators: validators::MediaValidators,
    retries: Arc<super::retry::RetryMemory>,
    slow: super::direct::SlowStreams,
    failed_plays: Mutex<HashMap<String, SystemTime>>,
    served_plays: Mutex<HashMap<String, SystemTime>>,
    last_connection_warn: Mutex<Option<Instant>>,
    in_flight: AtomicUsize,
    request_counter: AtomicU64,
    request_prefix: String,
    shutdown: CancellationToken,
    tasks: TaskTracker,
}

impl RelayServer {
    pub async fn start(
        config: RelayConfig,
        dependencies: RelayDependencies,
    ) -> io::Result<RelayServer> {
        let scheme = if trust_gateway::is_allowed_scheme(&config.scheme) {
            config.scheme.to_ascii_lowercase()
        } else {
            "http".to_owned()
        };
        let tls = match (scheme.as_str(), config.tls) {
            ("https", Some(tls_config)) => Some(TlsAcceptor::from(tls_config)),
            ("https", None) => {
                let message = format!(
                    "listener failed on port {} scheme={scheme}: no certificate loaded",
                    config.port
                );
                dependencies.console.log_error(Component::Relay, &message);
                return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
            }
            _ => None,
        };
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, config.port)).await {
            Ok(listener) => listener,
            Err(error) => {
                dependencies.console.log_error(
                    Component::Relay,
                    &format!(
                        "listener failed on port {} scheme={scheme}: {error}",
                        config.port
                    ),
                );
                return Err(error);
            }
        };
        let local_addr = listener.local_addr()?;
        let timeout = config.timeout.unwrap_or(DEFAULT_TIMEOUT);
        let inner = Arc::new(Inner {
            port: local_addr.port(),
            scheme,
            header_deadline: timeout,
            idle_timeout: timeout,
            downstream_timeout: config
                .timeout
                .map_or(DEFAULT_DOWNSTREAM_TIMEOUT, |limit| limit.saturating_mul(4)),
            manifest_deadline: timeout,
            verbose: config.verbose,
            tls,
            dependencies,
            targets: TargetResolver::new(),
            live_playlists: super::live::history::History::default(),
            validators: validators::MediaValidators::default(),
            retries: Arc::new(super::retry::RetryMemory::default()),
            slow: super::direct::SlowStreams::default(),
            failed_plays: Mutex::new(HashMap::new()),
            served_plays: Mutex::new(HashMap::new()),
            last_connection_warn: Mutex::new(None),
            in_flight: AtomicUsize::new(0),
            request_counter: AtomicU64::new(0),
            request_prefix: uuid::Uuid::new_v4().simple().to_string(),
            shutdown: CancellationToken::new(),
            tasks: TaskTracker::new(),
        });
        let accept = std::sync::Arc::clone(&inner);
        inner.tasks.spawn(accept_loop(accept, listener));
        Ok(RelayServer { inner, local_addr })
    }

    pub fn port(&self) -> u16 {
        self.local_addr.port()
    }

    pub fn scheme(&self) -> &str {
        &self.inner.scheme
    }

    pub fn in_flight(&self) -> usize {
        self.inner.in_flight.load(Ordering::SeqCst)
    }

    pub fn remembered_bases(&self) -> usize {
        self.inner.targets.remembered()
    }

    pub async fn stop(&self) {
        self.inner.shutdown.cancel();
        self.inner.tasks.close();
        self.inner.tasks.wait().await;
        self.inner.report_retries(true);
        self.inner.dependencies.stats.playback.close_all(
            (self.inner.dependencies.now)(),
            &self.inner.dependencies.console,
        );
    }
}

impl Drop for RelayServer {
    fn drop(&mut self) {
        self.inner.shutdown.cancel();
    }
}

async fn accept_loop(inner: Arc<Inner>, listener: TcpListener) {
    loop {
        let accepted = tokio::select! {
            () = inner.shutdown.cancelled() => return,
            result = listener.accept() => result,
        };
        match accepted {
            Ok((stream, _)) => {
                let _ = stream.set_nodelay(true);
                let connection = Arc::clone(&inner);
                inner.tasks.spawn(async move {
                    serve_connection(connection, stream).await;
                });
            }
            Err(error) => {
                inner.connection_failure(
                    &inner.next_id("accept"),
                    Instant::now(),
                    &format!("accept_{:?}", error.kind()),
                );
                tokio::select! {
                    () = inner.shutdown.cancelled() => return,
                    () = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        }
    }
}

async fn serve_connection(inner: Arc<Inner>, stream: TcpStream) {
    let started = Instant::now();
    let connection_id = inner.next_id("connection");
    let abort = inner.shutdown.child_token();
    match inner.tls.clone() {
        Some(acceptor) => {
            let handshake = tokio::select! {
                () = abort.cancelled() => return,
                result = tokio::time::timeout(inner.header_deadline, acceptor.accept(stream)) => result,
            };
            match handshake {
                Ok(Ok(tls)) => drive(inner, TokioIo::new(tls), abort).await,
                Ok(Err(_)) => {
                    inner.connection_failure(&connection_id, started, "tls_handshake_failed")
                }
                Err(_) => {
                    inner.connection_failure(&connection_id, started, "tls_handshake_timeout")
                }
            }
        }
        None => drive(inner, TokioIo::new(stream), abort).await,
    }
}

async fn drive<Io>(inner: Arc<Inner>, io: Io, abort: CancellationToken)
where
    Io: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let started = Instant::now();
    let connection_id = inner.next_id("http");
    let service_inner = std::sync::Arc::clone(&inner);
    let service_abort = abort.clone();
    let service = service_fn(move |request: Request<Incoming>| {
        let inner = std::sync::Arc::clone(&service_inner);
        let abort = service_abort.clone();
        async move { Ok::<_, Infallible>(handle(inner, request, abort).await) }
    });
    let connection = http1::Builder::new()
        .keep_alive(true)
        .serve_connection(io, service);
    tokio::select! {
        () = abort.cancelled() => {}
        result = connection => {
            if let Err(error) = result && error.is_parse() { inner.connection_failure(&connection_id, started, "http_parse_failed"); }
        }
    }
}

struct InFlight(Arc<Inner>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Exchange {
    retry_attempt: Option<super::retry::RetryAttempt>,
    response_kind: Option<crate::stats::RelayKind>,
    method: Method,
    path: String,
    player_query: String,
    target: String,
    upstream_class: bool,
    started: Instant,
    header_ms: i64,
    status: u16,
    lazy_state: Option<String>,
    lazy_wait_ms: i64,
    lazy_generator: Option<String>,
    suppressed: bool,
    recovery: bool,
    retry_reason: Option<String>,
    request_id: String,
    stream_id: String,
    player_status: u16,
    cf_ray: Option<String>,
}

impl Exchange {
    fn sample(&self, bytes_sent: u64, failure: Option<&str>) -> TimingSample {
        TimingSample {
            suppressed: self.suppressed,
            recovery: self.recovery,
            retry_reason: self.retry_reason.clone(),
            request_id: self.request_id.clone(),
            stream_id: self.stream_id.clone(),
            player_status: self.player_status,
            playlist_shape: None,
            method: self.method.as_str().to_owned(),
            local_path: self.path.clone(),
            target_url: self.target.clone(),
            status: self.status,
            header_ms: self.header_ms,
            total_ms: ms(self.started.elapsed()),
            bytes_sent,
            media: None,
            lazy_state: self.lazy_state.clone(),
            lazy_wait_ms: self.lazy_wait_ms,
            lazy_generator: self.lazy_generator.clone(),
            failure: failure.map(str::to_owned),
            cf_ray: self.cf_ray.clone(),
        }
    }
}

struct HeaderAttempt<'a> {
    inner: &'a Inner,
    exchange: &'a Exchange,
    complete: bool,
}

impl<'a> HeaderAttempt<'a> {
    fn new(inner: &'a Inner, exchange: &'a Exchange) -> Self {
        Self {
            inner,
            exchange,
            complete: false,
        }
    }
}

impl Drop for HeaderAttempt<'_> {
    fn drop(&mut self) {
        if !self.complete {
            let sample = self.exchange.sample(0, Some("client_disconnect"));
            self.inner.record_hitch(&sample);
        }
    }
}

struct ChannelSink {
    sender: mpsc::Sender<Bytes>,
    idle: Duration,
    written: u64,
}

impl ManifestSink for ChannelSink {
    async fn write(&mut self, chunk: Bytes) -> io::Result<()> {
        let size = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        match self.sender.try_send(chunk) {
            Ok(()) => {
                self.written += size;
                Ok(())
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "client went away",
            )),
            Err(mpsc::error::TrySendError::Full(chunk)) => {
                match tokio::time::timeout(self.idle, self.sender.send(chunk)).await {
                    Err(_) => Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "client write stalled",
                    )),
                    Ok(Err(_)) => Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "client went away",
                    )),
                    Ok(Ok(())) => {
                        self.written += size;
                        Ok(())
                    }
                }
            }
        }
    }
}

fn local_manifest(manifest: String, is_head: bool) -> Response<Body> {
    let length = HeaderValue::from(manifest.len());
    let body = if is_head {
        Empty::new().map_err(never).boxed()
    } else {
        Full::new(Bytes::from(manifest)).map_err(never).boxed()
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static(crate::local::MANIFEST_TYPE),
    );
    headers.insert(CONTENT_LENGTH, length);
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn status_only(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Empty::new().map_err(never).boxed());
    *response.status_mut() = status;
    response
}

fn never(impossible: Infallible) -> io::Error {
    match impossible {}
}

fn ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

pub fn query_value(raw_query: &str, key: &str) -> Option<String> {
    url::form_urlencoded::parse(raw_query.as_bytes())
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.into_owned())
}

impl Inner {
    fn next_id(&self, kind: &str) -> String {
        format!(
            "{kind}-{}-{:x}",
            self.request_prefix,
            self.request_counter.fetch_add(1, Ordering::Relaxed) + 1
        )
    }

    fn reject(
        &self,
        request: &Request<Incoming>,
        id: &str,
        status: StatusCode,
        reason: &str,
        started: Instant,
    ) -> Response<Body> {
        self.record_hitch(&TimingSample {
            suppressed: false,
            recovery: false,
            retry_reason: None,
            request_id: id.to_owned(),
            stream_id: String::new(),
            player_status: status.as_u16(),
            playlist_shape: None,
            method: request.method().to_string(),
            local_path: request.uri().path().to_owned(),
            target_url: String::new(),
            status: 0,
            header_ms: -1,
            total_ms: ms(started.elapsed()),
            bytes_sent: 0,
            media: None,
            lazy_state: None,
            lazy_wait_ms: -1,
            lazy_generator: None,
            failure: Some(reason.to_owned()),
            cf_ray: None,
        });
        status_only(status)
    }

    fn record_hitch(&self, sample: &TimingSample) {
        self.record_ordered_hitch(sample, None, hitch::relay_kind(sample));
    }

    fn record_exchange(&self, exchange: &Exchange, sample: &TimingSample) {
        let kind = exchange
            .response_kind
            .unwrap_or_else(|| hitch::relay_kind(sample));
        self.record_ordered_hitch(sample, exchange.retry_attempt.as_ref(), kind);
    }

    fn record_ordered_hitch(
        &self,
        sample: &TimingSample,
        attempt: Option<&super::retry::RetryAttempt>,
        kind: crate::stats::RelayKind,
    ) {
        let performance = &self.dependencies.stats.performance;
        if performance.enabled() && sample.method.eq_ignore_ascii_case("GET") {
            let failed = sample.status >= 400
                || sample
                    .failure
                    .as_deref()
                    .is_some_and(|field| !field.trim().is_empty());
            performance.record_relay(
                kind,
                failed,
                sample.header_ms,
                sample.total_ms,
                sample.bytes_sent,
            );
        }
        let now = (self.dependencies.now)();
        if sample.method.eq_ignore_ascii_case("GET")
            && matches!(sample.player_status, 200 | 206)
            && sample.bytes_sent > 0
            && sample.failure.is_none()
        {
            let succeeded = || self.route_succeeded(sample, kind, now);
            if let Some(attempt) = attempt {
                attempt.succeeded(succeeded);
            } else {
                succeeded();
            }
        }
        self.route_delivered(sample, attempt, kind, now);
        let diagnostic = self.dependencies.hitch.analyze(sample, now);
        self.dependencies.stats.performance.record_diagnostics(
            diagnostic
                .as_ref()
                .map_or("", |diagnostic| diagnostic.reasons.as_str()),
            sample.status,
        );
        self.dependencies.stats.playback.request(
            sample,
            diagnostic
                .as_ref()
                .map_or("", |diagnostic| diagnostic.reasons.as_str()),
            now,
            &self.dependencies.console,
        );
        self.report_retries(false);
        let recover = || {
            let slow = self.slow.observe(sample, &self.dependencies.console);
            if let Some(reason) = self.route_failure(sample, kind, slow) {
                self.route_failed(sample, reason, now);
            }
        };
        if let Some(attempt) = attempt {
            attempt.while_current(recover);
        } else {
            recover();
        }
        if sample.status < 300 && sample.failure.is_none() {
            self.dependencies.hitch.record_diagnostic(
                sample,
                now,
                &self.dependencies.console,
                &self.dependencies.log,
                diagnostic,
            );
            if self.verbose {
                self.dependencies.log.line(&format!("[relay][debug] req={} kind={} host={} status={} elapsed_ms={} bytes={} sent={}", sample.request_id, match kind { crate::stats::RelayKind::Manifest => "manifest", crate::stats::RelayKind::Segment => "segment", crate::stats::RelayKind::Other => "other" }, crate::diagnostics::host(&sample.target_url), sample.status, sample.total_ms, sample.bytes_sent, sample.player_status));
            }
        }
    }
}

pub fn play_url(port: u16, scheme: &str, play_id: &str, file: &str, target: &str) -> String {
    format!(
        "{scheme}://127.0.0.1:{port}/play/{play_id}/{file}?target={}",
        targets::encode_target_parameter(target)
    )
}

mod range;
mod streaming;
use streaming::*;

mod retry;
