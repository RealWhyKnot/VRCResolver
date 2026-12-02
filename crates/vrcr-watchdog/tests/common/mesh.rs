use std::collections::VecDeque;
use std::future::Future;
use std::io::Write;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Bytes, Message};

use vrcr_shared::console::{Console, Style};
use vrcr_shared::log::Log;
use vrcr_shared::wire::{SUBPROTOCOL_V3, action};
use vrcr_watchdog::mesh::{Config, MeshClient};
use vrcr_watchdog::reports::ReportsSwitch;
use vrcr_watchdog::stats::Stats;

pub(crate) const MEDIA: &str = "https://media.example/v.mp4";
pub(crate) const DEFAULT_WELCOME: &str =
    r#"{"action":"welcome","protocol_version":1,"node":"fake"}"#;
const WELCOME_THEN_CLOSE: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Accept,
    Refuse,
    Hang,
    SlowAccept,
    WelcomeThenClose,
    Blackhole,
}

enum Command {
    Text(String),
    Binary(Vec<u8>),
    Close,
    Abort,
}

const QUEUED_FRAMES: usize = 256;

#[derive(Clone)]
pub(crate) struct Connection {
    pub index: u32,
    sender: mpsc::Sender<Command>,
}

impl Connection {
    fn queue(&self, command: Command) {
        if let Err(TrySendError::Full(_)) = self.sender.try_send(command) {
            panic!(
                "mesh fixture connection {} has {QUEUED_FRAMES} unsent frames",
                self.index
            );
        }
    }

    pub(crate) fn text(&self, into: impl Into<String>) {
        self.queue(Command::Text(into.into()));
    }

    pub(crate) fn binary(&self, bytes: Vec<u8>) {
        self.queue(Command::Binary(bytes));
    }

    pub(crate) fn close(&self) {
        self.queue(Command::Close);
    }

    pub(crate) fn abort(&self) {
        self.queue(Command::Abort);
    }

    pub(crate) fn resolved(&self, id: &str) {
        self.text(format!(
            r#"{{"action":"resolved","id":"{id}","url":"{MEDIA}"}}"#
        ));
    }
}

pub(crate) type BoxFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
pub(crate) type Handler = Arc<dyn Fn(Connection, String) -> BoxFuture + Send + Sync>;
pub(crate) type Policy = Arc<dyn Fn(u32) -> Mode + Send + Sync>;
pub(crate) type Welcome = Arc<dyn Fn(u32, Option<&Value>) -> String + Send + Sync>;

pub(crate) fn handler<F, Fut>(file: F) -> Handler
where
    F: Fn(Connection, String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Arc::new(move |connection, id| Box::pin(file(connection, id)))
}

pub(crate) fn policy(callback: impl Fn(u32) -> Mode + Send + Sync + 'static) -> Policy {
    Arc::new(callback)
}

pub(crate) struct Options {
    pub policy: Policy,
    pub on_resolve: Handler,
    pub on_connect: Option<Handler>,
    pub welcome: Welcome,
    pub v3: bool,
    pub slow_accept: Duration,
    pub close_after: Arc<dyn Fn(u32) -> Option<Duration> + Send + Sync>,
    pub gate_later_connections: bool,
    pub on_attempt: Option<Arc<dyn Fn(u32) + Send + Sync>>,
}

impl Options {
    pub(crate) fn new(policy: Policy) -> Options {
        Options {
            policy,
            on_resolve: handler(|connection: Connection, id: String| async move {
                connection.resolved(&id)
            }),
            on_connect: None,
            welcome: Arc::new(|_, _| DEFAULT_WELCOME.to_owned()),
            v3: false,
            slow_accept: Duration::from_secs(2),
            close_after: Arc::new(|_| None),
            gate_later_connections: false,
            on_attempt: None,
        }
    }

    pub(crate) fn on_resolve(mut self, callback: Handler) -> Options {
        self.on_resolve = callback;
        self
    }

    pub(crate) fn silent_resolve(self) -> Options {
        self.on_resolve(handler(|_connection: Connection, _id: String| async {}))
    }
}

#[derive(Default)]
pub(crate) struct Record {
    pub paths: Vec<String>,
    pub user_agents: Vec<String>,
    pub resolves: Vec<(u32, String)>,
    pub request_json: Vec<String>,
    pub pings: Vec<u32>,
    pub texts: Vec<(u32, Value)>,
}

pub(crate) struct Server {
    pub port: u16,
    attempts: Arc<AtomicU32>,
    connections: Arc<AtomicU32>,
    record: Arc<Mutex<Record>>,
    gate: watch::Sender<bool>,
    accept_loop: Mutex<Option<JoinHandle<()>>>,
}

struct Shared {
    options: Options,
    attempts: Arc<AtomicU32>,
    connections: Arc<AtomicU32>,
    record: Arc<Mutex<Record>>,
    gate: watch::Receiver<bool>,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Server {
    pub(crate) async fn start(options: Options) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let port = listener
            .local_addr()
            .unwrap_or_else(|error| panic!("{error}"))
            .port();
        let attempts = Arc::new(AtomicU32::new(0));
        let connections = Arc::new(AtomicU32::new(0));
        let record = Arc::new(Mutex::new(Record::default()));
        let (gate, gate_receiver) = watch::channel(false);
        let shared = Arc::new(Shared {
            options,
            attempts: Arc::clone(&attempts),
            connections: Arc::clone(&connections),
            record: Arc::clone(&record),
            gate: gate_receiver,
        });
        let accept_loop = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let attempt = shared.attempts.fetch_add(1, Ordering::SeqCst) + 1;
                if let Some(callback) = &shared.options.on_attempt {
                    callback(attempt);
                }
                tokio::spawn(Arc::clone(&shared).handle(stream, attempt));
            }
        });
        Server {
            port,
            attempts,
            connections,
            record,
            gate,
            accept_loop: Mutex::new(Some(accept_loop)),
        }
    }

    pub(crate) fn url(&self) -> String {
        format!("ws://127.0.0.1:{}/mesh", self.port)
    }

    pub(crate) fn attempts(&self) -> u32 {
        self.attempts.load(Ordering::SeqCst)
    }

    pub(crate) fn connections(&self) -> u32 {
        self.connections.load(Ordering::SeqCst)
    }

    pub(crate) fn record<R>(&self, callback: impl FnOnce(&Record) -> R) -> R {
        callback(&lock(&self.record))
    }

    pub(crate) fn resolves(&self) -> Vec<(u32, String)> {
        self.record(|record| record.resolves.clone())
    }

    pub(crate) fn open_gate(&self) {
        self.gate.send_replace(true);
    }

    pub(crate) fn stop_accepting(&self) {
        if let Some(handle) = lock(&self.accept_loop).take() {
            handle.abort();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop_accepting();
    }
}

async fn read_head(stream: &mut TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buffer.windows(4).any(|bytes| bytes == b"\r\n\r\n") && buffer.len() < 16 * 1024 {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
        }
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

fn header<'a>(head: &'a str, name: &str) -> &'a str {
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
        .map_or("", |(_, value)| value.trim())
}

impl Shared {
    fn note_request(&self, path: &str, user_agent: &str) {
        let mut guard = lock(&self.record);
        guard.paths.push(path.to_owned());
        guard.user_agents.push(user_agent.to_owned());
    }

    async fn handle(self: Arc<Self>, mut stream: TcpStream, attempt: u32) {
        let mode = (self.options.policy)(attempt);
        match mode {
            Mode::Refuse | Mode::Hang => {
                let head = read_head(&mut stream).await;
                let path = head
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                self.note_request(&path, header(&head, "user-agent"));
                if mode == Mode::Refuse {
                    let _ = stream
                        .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    let _ = stream.shutdown().await;
                } else {
                    std::future::pending::<()>().await;
                }
                return;
            }
            Mode::SlowAccept => tokio::time::sleep(self.options.slow_accept).await,
            _ => {}
        }
        if self.options.gate_later_connections && self.connections.load(Ordering::SeqCst) >= 1 {
            let mut gate = self.gate.clone();
            let _ = gate.wait_for(|flag| *flag).await;
        }
        let callback = Upgrade(Arc::clone(&self));
        let Ok(websocket) = tokio_tungstenite::accept_hdr_async(stream, callback).await else {
            return;
        };
        let index = self.connections.fetch_add(1, Ordering::SeqCst) + 1;
        let close_after = if mode == Mode::WelcomeThenClose {
            Some(WELCOME_THEN_CLOSE)
        } else {
            (self.options.close_after)(attempt)
        };
        self.serve(index, websocket, close_after, mode == Mode::Blackhole)
            .await;
    }

    async fn serve(
        self: Arc<Self>,
        index: u32,
        websocket: tokio_tungstenite::WebSocketStream<TcpStream>,
        close_after: Option<Duration>,
        silent: bool,
    ) {
        let (mut sink, mut stream) = websocket.split();
        let (sender, mut commands) = mpsc::channel(QUEUED_FRAMES);
        let connection = Connection { index, sender };
        let mut queued: VecDeque<Value> = VecDeque::new();
        if self.options.v3 {
            loop {
                match stream.next().await {
                    Some(Ok(Message::Text(utf8_bytes))) => {
                        let value: Value =
                            serde_json::from_str(utf8_bytes.as_str()).unwrap_or(Value::Null);
                        lock(&self.record).texts.push((index, value.clone()));
                        if value["action"] == action::CLIENT_HELLO {
                            let welcome = (self.options.welcome)(index, Some(&value));
                            connection.text(welcome);
                            break;
                        }
                        queued.push_back(value);
                    }
                    Some(Ok(_)) => {}
                    _ => return,
                }
            }
        } else {
            connection.text((self.options.welcome)(index, None));
        }
        if let Some(callback) = &self.options.on_connect {
            callback(connection.clone(), String::new()).await;
        }
        if let Some(delay) = close_after {
            let connection = connection.clone();
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                connection.close();
            });
        }
        for value in queued.drain(..) {
            self.on_text(
                &connection,
                value,
                TextMode {
                    silent,
                    record_text: false,
                },
            )
            .await;
        }
        loop {
            tokio::select! {
                command = commands.recv() => {
                    let sent = match command {
                        None | Some(Command::Abort) => return,
                        Some(Command::Text(text)) => sink.send(Message::text(text)).await,
                        Some(Command::Binary(bytes)) => sink.send(Message::Binary(Bytes::from(bytes))).await,
                        Some(Command::Close) => sink.send(Message::Close(Some(CloseFrame {
                            code: CloseCode::Normal,
                            reason: "scripted close".into(),
                        }))).await,
                    };
                    if sent.is_err() {
                        return;
                    }
                }
                message = stream.next() => {
                    let text = match message {
                        Some(Ok(Message::Text(utf8_bytes))) => utf8_bytes,
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                        Some(Ok(_)) => continue,
                    };
                    let value: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
                    self.on_text(&connection, value, TextMode { silent, record_text: true }).await;
                }
            }
        }
    }

    async fn on_text(&self, connection: &Connection, value: Value, mode: TextMode) {
        if mode.record_text {
            lock(&self.record)
                .texts
                .push((connection.index, value.clone()));
        }
        let name = value["action"].as_str().unwrap_or_default();
        if name == action::PING {
            lock(&self.record).pings.push(connection.index);
            if !mode.silent {
                connection.text(r#"{"action":"pong"}"#);
            }
            return;
        }
        if name != action::RESOLVE {
            return;
        }
        let id = value["id"].as_str().unwrap_or_default().to_owned();
        {
            let mut guard = lock(&self.record);
            guard.resolves.push((connection.index, id.clone()));
            guard.request_json.push(value.to_string());
        }
        if !mode.silent {
            (self.options.on_resolve)(connection.clone(), id).await;
        }
    }
}

#[derive(Clone)]
pub(crate) struct Capture(Arc<Mutex<Vec<u8>>>, Arc<TempDir>);

impl Default for Capture {
    fn default() -> Self {
        Self(
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(TempDir::new().expect("capture directory")),
        )
    }
}

impl Write for Capture {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        lock(&self.0).extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    pub(crate) fn console(&self) -> Console {
        self.console_with_style(Style::plain())
    }

    pub(crate) fn console_with_style(&self, style: Style) -> Console {
        let console = Console::new(Box::new(self.clone()), style, String::new);
        console.tee_to(Log::to_file(&self.1.path().join("console-detail.log")));
        console
    }

    pub(crate) fn logs(&self) -> String {
        let console = self.text();
        assert!(
            !console.contains(" * ["),
            "technical console output: {console}"
        );
        std::fs::read_to_string(self.1.path().join("console-detail.log")).unwrap_or_default()
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&lock(&self.0)).into_owned()
    }
}

pub(crate) struct TestClient {
    pub client: MeshClient,
    pub output: Capture,
    pub hosts: Arc<Mutex<Vec<String>>>,
    pub dir: TempDir,
}

impl TestClient {
    pub(crate) fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("watchdog.log")).unwrap_or_default()
    }
}

pub(crate) fn client_for(server: &Server, tweak: impl FnOnce(&mut Config)) -> TestClient {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    client_in(dir, server, tweak)
}

pub(crate) fn client_in(
    dir: TempDir,
    server: &Server,
    tweak: impl FnOnce(&mut Config),
) -> TestClient {
    let output = Capture::default();
    let hosts = Arc::new(Mutex::new(Vec::new()));
    let mut config = Config::new(dir.path(), "test");
    config.reports = ReportsSwitch::new(true);
    let url = server.url();
    let seen = Arc::clone(&hosts);
    config.url_for_host = Arc::new(move |host: &str| {
        lock(&seen).push(host.to_owned());
        url.clone()
    });
    tweak(&mut config);
    let console = output.console();
    let client = MeshClient::new(
        config,
        console,
        Log::to_file(&dir.path().join("watchdog.log")),
        Arc::new(Stats::new(std::time::SystemTime::now())),
    );
    TestClient {
        client,
        output,
        hosts,
        dir,
    }
}

pub(crate) fn fixed_backoff(ms: u64) -> Arc<dyn Fn(u32) -> u64 + Send + Sync> {
    Arc::new(move |_| ms)
}

pub(crate) async fn wait_until(condition: impl Fn() -> bool, timeout_ms: u64, what: &str) {
    let started = std::time::Instant::now();
    while !condition() {
        assert!(
            started.elapsed() < Duration::from_millis(timeout_ms),
            "{what} not reached within {timeout_ms} ms"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

struct Upgrade(Arc<Shared>);

impl Callback for Upgrade {
    fn on_request(
        self,
        request: &Request,
        mut response: Response,
    ) -> Result<Response, ErrorResponse> {
        let user_agent = request
            .headers()
            .get("user-agent")
            .and_then(|header| header.to_str().ok())
            .unwrap_or_default();
        self.0.note_request(request.uri().path(), user_agent);
        let asked_v3 = request
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|header| header.to_str().ok())
            .is_some_and(|part| part.split(',').any(|text| text.trim() == SUBPROTOCOL_V3));
        if self.0.options.v3 && asked_v3 {
            response.headers_mut().insert(
                "sec-websocket-protocol",
                HeaderValue::from_static(SUBPROTOCOL_V3),
            );
        }
        Ok(response)
    }
}

#[derive(Clone, Copy)]
struct TextMode {
    silent: bool,
    record_text: bool,
}
