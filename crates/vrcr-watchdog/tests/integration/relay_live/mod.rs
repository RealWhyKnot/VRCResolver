use std::fmt::Write as _;

use std::collections::VecDeque;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use futures_util::Stream;
use http::header::HeaderValue;
use http::{HeaderMap, Method, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;
use vrcr_shared::first_party::FirstPartyPolicy;
use vrcr_shared::log::Log;
use vrcr_watchdog::clock;
use vrcr_watchdog::mesh::connect::platform_tls;
use vrcr_watchdog::relay::server::RelayDependencies;
use vrcr_watchdog::relay::targets::encode_target_parameter;
use vrcr_watchdog::relay::upstream::{ReqwestUpstream, Sending};
use vrcr_watchdog::relay::{
    HitchDetector, RelayActivity, RelayConfig, RelayServer, Upstream, UpstreamError,
    UpstreamRequest, UpstreamResponse,
};
use vrcr_watchdog::stats::Stats;

use crate::common::mesh::{Capture, lock};

const WITHIN: Duration = Duration::from_secs(5);
const MANIFEST: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\nhttps://us1.vrcresolver.com/api/proxy/hls/seg_000001.ts?playback_id=t\n#EXTINF:2,\nhttps://us1.vrcresolver.com/api/proxy/hls/seg_000002.ts?playback_id=t\n#EXTINF:2,\nseg_000003.ts\n#EXT-X-ENDLIST\n";
const LIVE_MANIFEST: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:7\n#EXTINF:2,\nseg_000007.ts\n#EXTINF:2,\nseg_000008.ts\n#EXTINF:2,\nseg_000009.ts\n";
const RAY: &str = "8f2c1b3a4d5e6f70-IAD";
static ZEROS: [u8; 65536] = [0; 65536];

#[derive(Clone)]
struct Seen {
    method: Method,
    url: String,
    headers: HeaderMap,
}

#[derive(Default)]
struct Script {
    seen: Mutex<Vec<Seen>>,
    open: Arc<AtomicUsize>,
}

impl Script {
    fn open(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }

    fn snapshot(&self) -> Vec<Seen> {
        lock(&self.seen).clone()
    }

    fn seen_urls(&self) -> Vec<String> {
        lock(&self.seen)
            .iter()
            .map(|seen| seen.url.clone())
            .collect()
    }
}

struct OpenGuard(Arc<AtomicUsize>);

impl OpenGuard {
    fn new(counter: &Arc<AtomicUsize>) -> OpenGuard {
        counter.fetch_add(1, Ordering::SeqCst);
        OpenGuard(std::sync::Arc::clone(counter))
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

enum Tail {
    End,
    Pending,
    Endless,
}

struct ScriptBody {
    chunks: VecDeque<io::Result<Bytes>>,
    tail: Tail,
    _open: OpenGuard,
}

impl Stream for ScriptBody {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(chunk) = self.chunks.pop_front() {
            return Poll::Ready(Some(chunk));
        }
        match self.tail {
            Tail::End => Poll::Ready(None),
            Tail::Pending => Poll::Pending,
            Tail::Endless => Poll::Ready(Some(Ok(Bytes::from_static(&ZEROS)))),
        }
    }
}

fn respond(
    open: &Arc<AtomicUsize>,
    status: u16,
    headers: &[(&'static str, String)],
    chunks: Vec<io::Result<Bytes>>,
    tail: Tail,
) -> UpstreamResponse {
    let mut map = HeaderMap::new();
    for (key, value) in headers {
        map.append(
            *key,
            HeaderValue::from_str(value).unwrap_or_else(|error| panic!("{error}")),
        );
    }
    UpstreamResponse {
        final_url: None,
        direct: false,
        status: StatusCode::from_u16(status).unwrap_or_else(|error| panic!("{error}")),
        headers: map,
        body: Box::pin(ScriptBody {
            chunks: chunks.into(),
            tail,
            _open: OpenGuard::new(open),
        }),
    }
}

fn filled(len: usize, byte: u8) -> Vec<io::Result<Bytes>> {
    let mut output = Vec::new();
    let mut left = len;
    while left > 0 {
        let count = left.min(16 * 1024);
        output.push(Ok(Bytes::from(vec![byte; count])));
        left -= count;
    }
    output
}

impl Upstream for Script {
    fn send(&self, request: UpstreamRequest) -> Sending<'_> {
        lock(&self.seen).push(Seen {
            method: request.method.clone(),
            url: request.url.to_string(),
            headers: request.headers.clone(),
        });
        Box::pin(async move { self.script(&request).await })
    }
}

impl Script {
    async fn script(&self, request: &UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        let open = &self.open;
        let mut parts = request.url.path().split('/').skip(3);
        let mode = parts.next().unwrap_or_default().to_owned();
        let file = request
            .url
            .path()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        let range = request.headers.get("range").is_some();
        let transport_stream = || ("content-type", "video/mp2t".to_owned());
        let upstream_response = match mode.as_str() {
            message if message.starts_with("full-") => {
                let len: usize = message[5..]
                    .parse()
                    .unwrap_or_else(|error| panic!("{error}"));
                if range {
                    respond(
                        open,
                        206,
                        &[
                            ("content-range", format!("bytes 0-99/{len}")),
                            ("content-length", "100".to_owned()),
                            transport_stream(),
                        ],
                        filled(100, b'r'),
                        Tail::End,
                    )
                } else {
                    respond(
                        open,
                        200,
                        &[
                            ("content-length", len.to_string()),
                            transport_stream(),
                            ("cf-ray", "abc".to_owned()),
                            ("x-lazy-hls", "HIT".to_owned()),
                        ],
                        filled(len, b'v'),
                        Tail::End,
                    )
                }
            }
            "short" => {
                let mut headers = vec![("content-length", "1000".to_owned()), transport_stream()];
                if range {
                    headers.push(("content-range", "bytes 0-999/5000".to_owned()));
                }
                respond(
                    open,
                    if range { 206 } else { 200 },
                    &headers,
                    filled(500, b's'),
                    Tail::End,
                )
            }
            "throw" => {
                let mut chunks = filled(500, b't');
                chunks.push(Err(io::Error::other("boom")));
                respond(
                    open,
                    200,
                    &[("content-length", "1000".to_owned()), transport_stream()],
                    chunks,
                    Tail::End,
                )
            }
            "stall-body" => respond(
                open,
                200,
                &[("content-length", "1000".to_owned()), transport_stream()],
                filled(500, b'p'),
                Tail::Pending,
            ),
            "stall-headers" => std::future::pending().await,
            "startup-rejected" if request.method == Method::HEAD => respond(
                open,
                200,
                &[("content-length", "5000".to_owned()), transport_stream()],
                Vec::new(),
                Tail::End,
            ),
            "startup-rejected" => respond(
                open,
                403,
                &[("content-length", "0".to_owned()), transport_stream()],
                Vec::new(),
                Tail::End,
            ),
            "endless" => respond(open, 200, &[transport_stream()], Vec::new(), Tail::Endless),
            "fail" => return Err(UpstreamError::new("connect_error", "refused")),
            "status-404" | "status-500" => {
                let code = mode[7..].parse().unwrap_or_else(|error| panic!("{error}"));
                respond(
                    open,
                    code,
                    &[("content-length", "4".to_owned())],
                    vec![Ok(Bytes::from_static(b"nope"))],
                    Tail::End,
                )
            }
            "ray-500" => respond(
                open,
                500,
                &[
                    ("content-length", "4".to_owned()),
                    ("cf-ray", RAY.to_owned()),
                ],
                vec![Ok(Bytes::from_static(b"nope"))],
                Tail::End,
            ),
            "ray-endless" => respond(
                open,
                200,
                &[transport_stream(), ("cf-ray", RAY.to_owned())],
                Vec::new(),
                Tail::Endless,
            ),
            "hls" if file.ends_with(".m3u8") => respond(
                open,
                200,
                &[("content-type", "application/vnd.apple.mpegurl".to_owned())],
                MANIFEST
                    .as_bytes()
                    .chunks(7)
                    .map(|bytes| Ok(Bytes::copy_from_slice(bytes)))
                    .collect(),
                Tail::End,
            ),
            "hls" => respond(
                open,
                200,
                &[("content-length", "1000".to_owned()), transport_stream()],
                filled(1000, b'h'),
                Tail::End,
            ),
            "live" if file.ends_with(".m3u8") => respond(
                open,
                200,
                &[("content-type", "application/vnd.apple.mpegurl".to_owned())],
                vec![Ok(Bytes::from_static(LIVE_MANIFEST.as_bytes()))],
                Tail::End,
            ),
            "seg.ts" => respond(
                open,
                502,
                &[("content-length", "4".to_owned())],
                vec![Ok(Bytes::from_static(b"slow"))],
                Tail::End,
            ),
            "manifest-stall" => respond(
                open,
                200,
                &[("content-type", "application/vnd.apple.mpegurl".to_owned())],
                vec![Ok(Bytes::from_static(b"#EXTM3U\n"))],
                Tail::Pending,
            ),
            other => panic!("unknown mode {other}"),
        };
        Ok(upstream_response)
    }
}

struct Harness {
    server: RelayServer,
    script: Arc<Script>,
    output: Capture,
    stats: Arc<Stats>,
    activity: Arc<RelayActivity>,
}

fn dependencies(
    upstream: Arc<dyn Upstream>,
    output: &Capture,
) -> (RelayDependencies, Arc<Stats>, Arc<RelayActivity>) {
    let stats = Arc::new(Stats::new(SystemTime::now()));
    let activity = Arc::new(RelayActivity::new());
    let dependencies = RelayDependencies {
        recovery: Default::default(),
        upstream,
        policy: Arc::new(RwLock::new(FirstPartyPolicy::default())),
        activity: std::sync::Arc::clone(&activity),
        hitch: Arc::new(HitchDetector::new()),
        stats: std::sync::Arc::clone(&stats),
        manifests: Arc::default(),
        now: clock::system(),
        console: output.console(),
        log: Log::disabled(),
    };
    (dependencies, stats, activity)
}

async fn harness(timeout: Option<Duration>) -> Harness {
    let script = Arc::new(Script::default());
    let output = Capture::default();
    let (dependencies, stats, activity) = dependencies(Arc::<Script>::clone(&script), &output);
    let mut config = RelayConfig::http(0);
    config.timeout = timeout;
    let server = RelayServer::start(config, dependencies)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    Harness {
        server,
        script,
        output,
        stats,
        activity,
    }
}

async fn eventually(check: impl Fn() -> bool, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[derive(Debug)]
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    complete: bool,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct Connection {
    stream: TcpStream,
    buffer: Vec<u8>,
    port: u16,
}

impl Connection {
    async fn open(port: u16) -> Connection {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        Connection {
            stream,
            buffer: Vec::new(),
            port,
        }
    }

    async fn send_raw(&mut self, text: &str) {
        self.stream
            .write_all(text.as_bytes())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
    }

    async fn send(&mut self, method: &str, path: &str, extra: &[(&str, &str)]) {
        let mut text = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost.youtube.com:{}\r\n",
            self.port
        );
        for (key, value) in extra {
            let _ = write!(text, "{key}: {value}\r\n");
        }
        text.push_str("\r\n");
        self.send_raw(&text).await;
    }

    async fn get(&mut self, path: &str) -> Reply {
        self.send("GET", path, &[]).await;
        self.reply(false).await
    }

    async fn fill(&mut self) -> bool {
        let mut chunk = vec![0u8; 65536];
        match self.stream.read(&mut chunk).await {
            Ok(0) | Err(_) => false,
            Ok(count) => {
                self.buffer.extend_from_slice(&chunk[..count]);
                true
            }
        }
    }

    async fn need(&mut self, count: usize) -> bool {
        while self.buffer.len() < count {
            if !self.fill().await {
                return false;
            }
        }
        true
    }

    async fn line(&mut self) -> Option<String> {
        loop {
            if let Some(index) = self.buffer.windows(2).position(|bytes| bytes == b"\r\n") {
                let line = String::from_utf8_lossy(&self.buffer[..index]).into_owned();
                self.buffer.drain(..index + 2);
                return Some(line);
            }
            if !self.fill().await {
                return None;
            }
        }
    }

    async fn reply(&mut self, head: bool) -> Reply {
        tokio::time::timeout(WITHIN, self.read_reply(head))
            .await
            .unwrap_or_else(|_| panic!("no reply within {WITHIN:?}"))
    }

    async fn read_reply(&mut self, head: bool) -> Reply {
        let mut reply = Reply {
            status: 0,
            headers: Vec::new(),
            body: Vec::new(),
            complete: false,
        };
        let Some(status) = self.line().await else {
            return reply;
        };
        reply.status = status
            .split(' ')
            .nth(1)
            .and_then(|text| text.parse().ok())
            .unwrap_or_else(|| panic!("bad status line {status}"));
        loop {
            let Some(line) = self.line().await else {
                return reply;
            };
            if line.is_empty() {
                break;
            }
            if let Some((key, value)) = line.split_once(':') {
                reply
                    .headers
                    .push((key.trim().to_owned(), value.trim().to_owned()));
            }
        }
        if head || reply.status == 204 || reply.status == 304 {
            reply.complete = true;
            return reply;
        }
        if reply
            .header("transfer-encoding")
            .is_some_and(|text| text.eq_ignore_ascii_case("chunked"))
        {
            loop {
                let Some(size) = self.line().await else {
                    return reply;
                };
                let size =
                    usize::from_str_radix(size.split(';').next().unwrap_or_default().trim(), 16)
                        .unwrap_or_else(|error| panic!("{error}"));
                if size == 0 {
                    while let Some(trailer) = self.line().await {
                        if trailer.is_empty() {
                            reply.complete = true;
                            return reply;
                        }
                    }
                    return reply;
                }
                if !self.need(size + 2).await {
                    let count = self.buffer.len().min(size);
                    reply.body.extend(self.buffer.drain(..count));
                    return reply;
                }
                reply.body.extend(self.buffer.drain(..size));
                self.buffer.drain(..2);
            }
        }
        if let Some(len) = reply
            .header("content-length")
            .and_then(|line| line.parse::<usize>().ok())
        {
            let ok = self.need(len).await;
            let count = self.buffer.len().min(len);
            reply.body.extend(self.buffer.drain(..count));
            reply.complete = ok;
            return reply;
        }
        while self.fill().await {}
        reply.body = std::mem::take(&mut self.buffer);
        reply.complete = true;
        reply
    }
}

fn tls() -> rustls::ClientConfig {
    (*platform_tls().unwrap_or_else(|error| panic!("{error}"))).clone()
}

mod origin_stub;
use origin_stub::{local_child, play, stub_origin, upstream_url};

mod contracts_cases;
mod delivery_identity_cases;
mod direct_cases;
mod end_to_end_cases;

mod lifecycle_cases;

mod local_cases;

mod manifest_bindings_cases;
mod manifest_range_cases;
mod manifests_cases;

mod live_playlist_cases;
mod live_streaming_cases;

mod streaming_cases;

mod seek_abort_cases;

mod diagnostics_cases;
mod retry_cases;

mod ownership_cases;
mod retry_transport_cases;
mod revalidation_cases;
mod revalidation_identity_cases;
