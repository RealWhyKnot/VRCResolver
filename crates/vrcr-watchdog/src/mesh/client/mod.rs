use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, SystemTime};

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use vrcr_shared::console::{Component, Console};
use vrcr_shared::first_party::FirstPartyPolicy;
use vrcr_shared::log::Log;
use vrcr_shared::logutil::sanitize_for_console;
use vrcr_shared::native_fallback::NativeFallbackHosts;
use vrcr_shared::wire::{
    self, ClientHelloFrame, ResolveRequest, ResolveResponse, WelcomeCachedFrame, WelcomeFrame,
    action, fallback, feature, feedback, format,
};

use super::connect::{self, Probe, Socket};
use super::frames::{self, BinaryFrame};
use super::identity;
use super::welcome_cache::{self, WelcomeCache};
use crate::ipc::framing::correlation_id_suffix;
use crate::ipc::{Feedback, Mesh, MeshResult, caller_opted_into_v2};
use crate::reports::ReportsSwitch;
use crate::stats::Stats;

pub const PROXY_HOST: &str = "vrcresolver.com";
pub const RECONNECT_CAPS_SECONDS: [u64; 6] = [1, 2, 4, 8, 16, 30];
const MAX_RECENT_CORRELATION_IDS: usize = 256;
const RECENT_CORRELATION_IDS_TTL: Duration = Duration::from_secs(3600);
const MAX_RATE_LIMIT_COOLDOWN_SECONDS: i32 = 60;
const MAX_IDS_IN_LINE: usize = 8;
const PARSE_FAILURE_WINDOW: Duration = Duration::from_secs(60);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_QUIET_HANDOFFS: u32 = 2;
const HANDOFF_RECONNECT_MS: u64 = 150;

type UrlFor = Arc<dyn Fn(&str) -> String + Send + Sync>;
type Backoff = Arc<dyn Fn(u32) -> u64 + Send + Sync>;

pub fn mesh_url_for_host(host: &str) -> String {
    format!("wss://{}/mesh", host.trim())
}

pub fn should_send_client_hello(negotiated: Option<&str>) -> bool {
    negotiated == Some(wire::SUBPROTOCOL_V3)
}

fn random_u64() -> u64 {
    let bits = uuid::Uuid::new_v4().as_u128();
    u64::try_from(bits & u128::from(u64::MAX >> 2)).unwrap_or(0)
}

pub fn draw_backoff_ms(attempt: u32) -> u64 {
    let index = usize::try_from(attempt.saturating_sub(1))
        .unwrap_or(usize::MAX)
        .min(RECONNECT_CAPS_SECONDS.len() - 1);
    let cap_ms = RECONNECT_CAPS_SECONDS[index] * 1000;
    random_u64() % (cap_ms + 1)
}

#[derive(Clone)]
pub struct Config {
    pub proxy_host: String,
    pub url_for_host: UrlFor,
    pub user_agent: String,
    pub client_id_path: PathBuf,
    pub welcome_cache_path: PathBuf,
    pub heartbeat: Duration,
    pub pong_deadline: Duration,
    pub send_deadline: Duration,
    pub welcome_timeout: Duration,
    pub stall_probe_after: Duration,
    pub stall_pong_deadline: Duration,
    pub connect_deadline: Duration,
    pub reconnect_grace: Duration,
    pub stable_link_after: Duration,
    pub min_wake_spacing: Duration,
    pub next_backoff_ms: Backoff,
    pub reports: ReportsSwitch,
}

impl Config {
    pub fn new(state_root: &Path, version: &str) -> Config {
        Config {
            proxy_host: PROXY_HOST.to_owned(),
            url_for_host: Arc::new(mesh_url_for_host),
            user_agent: format!("VRCResolver-Watchdog/{version}"),
            client_id_path: state_root.join(identity::FILE_NAME),
            welcome_cache_path: state_root.join(welcome_cache::FILE_NAME),
            heartbeat: Duration::from_secs(45),
            pong_deadline: Duration::from_secs(10),
            send_deadline: Duration::from_secs(10),
            welcome_timeout: Duration::from_secs(1),
            stall_probe_after: Duration::from_secs(6),
            stall_pong_deadline: Duration::from_secs(4),
            connect_deadline: Duration::from_secs(8),
            reconnect_grace: Duration::from_secs(5),
            stable_link_after: Duration::from_secs(30),
            min_wake_spacing: Duration::from_secs(1),
            next_backoff_ms: Arc::new(draw_backoff_ms),
            reports: ReportsSwitch::default(),
        }
    }
}

fn lock<Guarded>(mutex: &Mutex<Guarded>) -> MutexGuard<'_, Guarded> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn secs(duration: Duration) -> String {
    format!("{}", duration.as_secs_f64())
}

fn has_feature(features: Option<&[String]>, name: &str) -> bool {
    features.is_some_and(|fields| fields.iter().any(|text| text == name))
}

struct Link {
    sink: AsyncMutex<SplitSink<Socket, Message>>,
    open: AtomicBool,
    abort: watch::Sender<bool>,
    down: watch::Sender<bool>,
    welcome: watch::Sender<bool>,
    was_ready: AtomicBool,
    probing: AtomicBool,
    last_probe: Mutex<Option<Instant>>,
}

impl Link {
    fn new(sink: SplitSink<Socket, Message>) -> Link {
        Link {
            sink: AsyncMutex::new(sink),
            open: AtomicBool::new(true),
            abort: watch::channel(false).0,
            down: watch::channel(false).0,
            welcome: watch::channel(false).0,
            was_ready: AtomicBool::new(false),
            probing: AtomicBool::new(false),
            last_probe: Mutex::new(None),
        }
    }

    fn is_down(&self) -> bool {
        *self.down.borrow()
    }

    fn is_open(&self) -> bool {
        self.open.load(Ordering::SeqCst) && !self.is_down()
    }

    fn abort(&self) {
        self.open.store(false, Ordering::SeqCst);
        self.abort.send_replace(true);
    }

    fn settle_welcome(&self) -> bool {
        self.welcome
            .send_if_modified(|flag| !std::mem::replace(flag, true))
    }

    async fn wait_down(&self) {
        let mut receiver = self.down.subscribe();
        let _ = receiver.wait_for(|flag| *flag).await;
    }
}

#[derive(Default)]
struct Server {
    protocol_version: i32,
    node: Option<String>,
    features: Option<Vec<String>>,
    warp_active: Option<bool>,
    server_version: Option<String>,
    yt_dlp_version: Option<String>,
    is_v3: bool,
    is_v4_native: bool,
    is_v5: bool,
    negotiated_format: String,
    is_msgpack: bool,
    current_host: String,
}

enum Attempt {
    Cancelled,
    Ended(Option<Arc<Link>>),
}

pub(super) enum CloseOutcome {
    GoingAway { reason: String },
    Clean { code: Option<u16>, reason: String },
    Error(String),
}

enum LinkWait {
    Ready(Arc<Link>),
    Reply(MeshResult),
    Gone,
}

enum ReplyWait {
    Got(MeshResult),
    Dropped,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Revocation {
    pub request_id: String,
    pub correlation_id: Option<String>,
    pub url: Option<String>,
    pub reason: Option<String>,
}

type RevocationSink = Arc<dyn Fn(&Revocation) + Send + Sync>;

struct Inner {
    config: Config,
    console: Console,
    log: Log,
    stats: Arc<Stats>,
    client_id: String,
    welcome_cache: WelcomeCache,
    tls: OnceLock<Result<Arc<rustls::ClientConfig>, String>>,
    first_party: Arc<RwLock<FirstPartyPolicy>>,
    native_fallback: Arc<RwLock<NativeFallbackHosts>>,
    server: Mutex<Server>,
    pending: Mutex<HashMap<String, oneshot::Sender<MeshResult>>>,
    inflight_correlation_ids: Mutex<HashMap<String, String>>,
    recent_correlation_ids: Mutex<HashMap<String, (String, Instant)>>,
    revoked: RwLock<Option<RevocationSink>>,
    parse_failures: Mutex<HashMap<String, (Instant, u32)>>,
    current: Mutex<Option<Arc<Link>>>,
    ready: Mutex<Option<Arc<Link>>>,
    link_ready: watch::Sender<u64>,
    connect_settled: watch::Sender<u64>,
    wake: watch::Sender<bool>,
    shutdown: watch::Sender<bool>,
    connect_in_flight: AtomicBool,
    link_down_since: Mutex<Instant>,
    link_ready_at: Mutex<Option<Instant>>,
    last_attempt_start: Mutex<Instant>,
    last_pong: Mutex<Option<Instant>>,
    last_inbound: Mutex<Option<Instant>>,
    reconnect_attempt: AtomicU32,
    was_connected: AtomicBool,
    quiet_handoff: AtomicBool,
    consecutive_handoffs: AtomicU32,
    console_outage: Mutex<Option<Instant>>,
    rate_limited_until: Mutex<Option<Instant>>,
    last_probe: Mutex<Probe>,
    runner: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct MeshClient {
    inner: Arc<Inner>,
}

impl MeshClient {
    pub fn new(config: Config, console: Console, log: Log, stats: Arc<Stats>) -> MeshClient {
        let client_id = identity::load_or_create(&config.client_id_path);
        let welcome_cache = WelcomeCache::new(config.welcome_cache_path.clone(), log.clone());
        let now = Instant::now();
        MeshClient {
            inner: Arc::new(Inner {
                config,
                console,
                log,
                stats,
                client_id,
                welcome_cache,
                tls: OnceLock::new(),
                first_party: Arc::new(RwLock::new(FirstPartyPolicy::default())),
                native_fallback: Arc::new(RwLock::new(NativeFallbackHosts::default())),
                server: Mutex::new(Server {
                    negotiated_format: format::JSON.to_owned(),
                    ..Server::default()
                }),
                pending: Mutex::new(HashMap::new()),
                inflight_correlation_ids: Mutex::new(HashMap::new()),
                recent_correlation_ids: Mutex::new(HashMap::new()),
                revoked: RwLock::new(None),
                parse_failures: Mutex::new(HashMap::new()),
                current: Mutex::new(None),
                ready: Mutex::new(None),
                link_ready: watch::channel(0).0,
                connect_settled: watch::channel(0).0,
                wake: watch::channel(false).0,
                shutdown: watch::channel(false).0,
                connect_in_flight: AtomicBool::new(false),
                link_down_since: Mutex::new(now),
                link_ready_at: Mutex::new(None),
                last_attempt_start: Mutex::new(now),
                last_pong: Mutex::new(None),
                last_inbound: Mutex::new(None),
                reconnect_attempt: AtomicU32::new(0),
                was_connected: AtomicBool::new(false),
                quiet_handoff: AtomicBool::new(false),
                consecutive_handoffs: AtomicU32::new(0),
                console_outage: Mutex::new(None),
                rate_limited_until: Mutex::new(None),
                last_probe: Mutex::new(Probe::default()),
                runner: Mutex::new(None),
            }),
        }
    }

    pub fn start(&self) {
        let handle = tokio::spawn(Arc::clone(&self.inner).run());
        *lock(&self.inner.runner) = Some(handle);
    }

    pub async fn stop(&self) {
        let inner = &self.inner;
        let link = lock(&inner.current).clone();
        inner.shutdown.send_replace(true);
        inner.fail_all_pending(fallback::SERVER_UNREACHABLE);
        if let Some(link) = link.filter(|link| link.is_open()) {
            let close = async {
                let mut sink = link.sink.lock().await;
                let _ = sink
                    .send(Message::Close(Some(CloseFrame {
                        code: CloseCode::Normal,
                        reason: "shutting down".into(),
                    })))
                    .await;
                drop(sink);
            };
            let _ = timeout(CLOSE_TIMEOUT, close).await;
        }
        let runner = lock(&inner.runner).take();
        if let Some(handle) = runner {
            let _ = handle.await;
        }
    }

    pub fn drop_connection(&self) {
        if let Some(link) = lock(&self.inner.current).clone() {
            link.abort();
        }
    }

    pub fn first_party(&self) -> Arc<RwLock<FirstPartyPolicy>> {
        Arc::clone(&self.inner.first_party)
    }

    pub fn native_fallback(&self) -> Arc<RwLock<NativeFallbackHosts>> {
        Arc::clone(&self.inner.native_fallback)
    }

    pub fn on_revocation(&self, sink: impl Fn(&Revocation) + Send + Sync + 'static) {
        *self
            .inner
            .revoked
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(sink));
    }

    pub fn client_id(&self) -> &str {
        &self.inner.client_id
    }

    pub fn server_protocol_version(&self) -> i32 {
        lock(&self.inner.server).protocol_version
    }

    pub fn server_node(&self) -> Option<String> {
        lock(&self.inner.server).node.clone()
    }

    pub fn server_version(&self) -> Option<String> {
        lock(&self.inner.server).server_version.clone()
    }

    pub fn yt_dlp_version(&self) -> Option<String> {
        lock(&self.inner.server).yt_dlp_version.clone()
    }

    pub fn warp_active(&self) -> Option<bool> {
        lock(&self.inner.server).warp_active
    }

    pub fn negotiated_format(&self) -> String {
        lock(&self.inner.server).negotiated_format.clone()
    }

    pub fn last_connect_probe(&self) -> Probe {
        *lock(&self.inner.last_probe)
    }

    pub fn reconnect_attempt(&self) -> u32 {
        self.inner.reconnect_attempt.load(Ordering::SeqCst)
    }
}

impl Mesh for MeshClient {
    fn current_node_host(&self) -> String {
        lock(&self.inner.server).current_host.clone()
    }

    fn is_connected(&self) -> bool {
        lock(&self.inner.current)
            .as_ref()
            .is_some_and(|link| link.is_open())
    }

    fn resolve(
        &self,
        request: &ResolveRequest,
        deadline: Instant,
    ) -> impl std::future::Future<Output = Result<MeshResult, String>> + Send {
        let inner = Arc::clone(&self.inner);
        let request = request.clone();
        async move { Ok(inner.resolve(request, deadline).await) }
    }

    fn send_playback_feedback(&self, playback_feedback: Feedback) {
        let inner = &self.inner;
        if !inner.config.reports.is_enabled() {
            return;
        }
        let Some(link) = lock(&inner.current).clone().filter(|link| link.is_open()) else {
            return;
        };
        if playback_feedback.url.is_empty() || playback_feedback.kind.is_empty() {
            return;
        }
        let (features, is_v4_native) = {
            let server = lock(&inner.server);
            (server.features.clone(), server.is_v4_native)
        };
        let features = features.as_deref();
        if !has_feature(features, feature::PLAYBACK_FEEDBACK) {
            return;
        }
        let v2 = has_feature(features, feature::PLAYBACK_FEEDBACK_V2);
        let v2_kind = matches!(
            playback_feedback.kind,
            feedback::RESOLVED_REJECTED | feedback::OG_FAILED | feedback::CACHE_PLAY
        );
        if v2_kind && !v2 {
            return;
        }
        let correlation_id = playback_feedback
            .correlation_id
            .clone()
            .or_else(|| inner.lookup_recent_correlation_id(&playback_feedback.url));
        let context = matches!(
            playback_feedback.kind,
            feedback::LOAD_FAILURE | feedback::SILENT_STALL
        )
        .then(|| {
            let mut context = inner
                .stats
                .playback
                .context(&playback_feedback.url)
                .unwrap_or_else(|| crate::diagnostics::FailureContext {
                    source: "unknown".to_owned(),
                    relay_stage: "no_request".to_owned(),
                    ..Default::default()
                });
            if let Some(signals) = &playback_feedback.signals {
                crate::diagnostics::apply_signals(&mut context, signals);
            }
            context
        });
        let detail = if v2 || context.is_some() {
            playback_feedback.detail.as_deref()
        } else {
            None
        };
        let payload = frames::playback_feedback_payload(crate::mesh::frames::PlaybackFeedback {
            url: &playback_feedback.url,
            kind: playback_feedback.kind,
            ms_since_open: playback_feedback.ms_since_open,
            client_id: &inner.client_id,
            correlation_id: correlation_id.as_deref(),
            source_url: playback_feedback.source_url.as_deref(),
            timestamp: SystemTime::now(),
            delivered_height: playback_feedback.delivered_height,
            detail,
            context: context.as_ref(),
            signals: playback_feedback.signals.as_ref(),
        });
        let inner = Arc::clone(inner);
        tokio::spawn(async move {
            if is_v4_native
                && let Ok(value) = serde_json::from_str::<Value>(&payload)
                && let Ok(bytes) = frames::encode_msgpack_control(&value)
            {
                let _ = inner.send_binary(&link, bytes).await;
                return;
            }
            let _ = inner.send_text(&link, payload).await;
        });
    }
}

struct PendingGuard<'client> {
    inner: &'client Inner,
    id: String,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.inner.forget_pending(&self.id);
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Inner {
    fn tls_config(&self) -> Result<Arc<rustls::ClientConfig>, String> {
        self.tls.get_or_init(connect::platform_tls).clone()
    }

    fn is_msgpack(&self) -> bool {
        lock(&self.server).is_msgpack
    }

    fn now() -> Instant {
        Instant::now()
    }

    fn forget_pending(&self, id: &str) {
        lock(&self.pending).remove(id);
        lock(&self.inflight_correlation_ids).remove(id);
    }

    fn ready_link(&self) -> Option<Arc<Link>> {
        lock(&self.ready).clone().filter(|link| !link.is_down())
    }
}

fn json_frame(response: &ResolveResponse) -> Vec<u8> {
    serde_json::to_vec(response).unwrap_or_default()
}

#[cfg(test)]
#[path = "../client_tests/mod.rs"]
mod tests;

mod connection;

mod heartbeat;

mod resolution;

mod protocol;
