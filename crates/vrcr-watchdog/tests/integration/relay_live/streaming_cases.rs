use super::*;

#[tokio::test]
async fn idle_connections_do_not_block_new_requests() {
    let harness = harness(None).await;
    let mut connections = Vec::new();
    for _ in 0..128 {
        connections.push(Connection::open(harness.server.port()).await);
    }
    let mut client = Connection::open(harness.server.port()).await;
    client.send("GET", "/missing", &[]).await;
    let reply = client.read_reply(false).await;
    assert_eq!(reply.status, 404);
    assert_eq!(harness.script.snapshot().len(), 0);
    harness.server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_rejects_before_touching_upstream() {
    let harness = harness(None).await;
    let port = harness.server.port();
    let good = play("gate", "seg.ts", &upstream_url("full-10", "seg.ts"));
    let mut connection = Connection::open(port).await;

    connection
        .send("GET", &good, &[("Origin", "https://evil.example")])
        .await;
    assert_eq!(connection.reply(false).await.status, 403);
    assert_eq!(connection.get("/not-play/gate/seg.ts").await.status, 404);
    connection
        .send("POST", &good, &[("Content-Length", "0")])
        .await;
    let reply = connection.reply(false).await;
    assert_eq!(reply.status, 405);
    assert_eq!(reply.header("allow"), Some("GET, HEAD"));
    assert_eq!(connection.get("/play/gate/seg.ts").await.status, 400);
    let evil = play("gate", "seg.ts", "https://example.com/api/proxy/seg.ts");
    assert_eq!(connection.get(&evil).await.status, 403);
    let file = play("gate", "seg.ts", "file:///C:/Windows/win.ini");
    assert_eq!(connection.get(&file).await.status, 403);
    connection
        .send_raw(&format!(
            "GET {good} HTTP/1.1\r\nHost: us1.vrcresolver.com:{port}\r\n\r\n"
        ))
        .await;
    assert_eq!(connection.reply(false).await.status, 403);
    connection
        .send_raw(&format!(
            "GET {good} HTTP/1.1\r\nHost: localhost.youtube.com:{}\r\n\r\n",
            port.wrapping_add(1)
        ))
        .await;
    assert_eq!(connection.reply(false).await.status, 403);

    assert_eq!(
        harness.script.seen_urls(),
        <[std::string::String; 0]>::default()
    );
    assert_eq!(
        harness.activity.wedged_port(&format!(
            "https://localhost.youtube.com:{port}/play/gate/seg.ts"
        )),
        None
    );
    assert_eq!(harness.stats.activity().relay_requests, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_body_streams_with_cleaned_headers() {
    let harness = harness(None).await;
    let mut connection = Connection::open(harness.server.port()).await;
    connection
        .send(
            "GET",
            &play("full", "seg.ts", &upstream_url("full-100000", "seg.ts")),
            &[
                ("Cookie", "session=secret"),
                ("Authorization", "Bearer secret"),
                ("Accept-Encoding", "gzip, br"),
                ("User-Agent", "AVProMobileVideo"),
            ],
        )
        .await;
    let reply = connection.reply(false).await;
    assert_eq!(reply.status, 200);
    assert!(reply.complete);
    assert_eq!(reply.header("content-length"), Some("100000"));
    assert_eq!(reply.header("content-type"), Some("video/mp2t"));
    assert_eq!(reply.header("x-lazy-hls"), Some("HIT"));
    assert_eq!(reply.header("cf-ray"), None);
    assert_eq!(reply.body.len(), 100_000);
    assert!(reply.body.iter().all(|byte| *byte == b'v'));

    let seen = harness.script.snapshot();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, Method::GET);
    assert_eq!(seen[0].url, upstream_url("full-100000", "seg.ts"));
    assert!(seen[0].headers.get("cookie").is_none());
    assert!(seen[0].headers.get("authorization").is_none());
    assert!(seen[0].headers.get("host").is_none());
    assert_eq!(seen[0].headers["accept-encoding"], "identity");
    assert_eq!(seen[0].headers["user-agent"], "AVProMobileVideo");

    assert!(
        eventually(
            || harness.stats.activity().upstream_relay_bytes == 100_000,
            WITHIN
        )
        .await
    );
    let activity = harness.stats.activity();
    assert_eq!(
        (activity.relay_requests, activity.upstream_relay_requests),
        (1, 1)
    );
    assert!(
        eventually(
            || harness.script.open() == 0 && harness.server.in_flight() == 0,
            WITHIN
        )
        .await
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn range_and_head_keep_the_connection_usable() {
    let harness = harness(None).await;
    let mut connection = Connection::open(harness.server.port()).await;
    let path = play("rng", "video.mp4", &upstream_url("full-5000", "video.mp4"));

    connection
        .send("GET", &path, &[("Range", "bytes=0-99")])
        .await;
    let reply = connection.reply(false).await;
    assert_eq!(reply.status, 206);
    assert_eq!(reply.header("content-range"), Some("bytes 0-99/5000"));
    assert_eq!(reply.body.len(), 100);
    assert!(reply.complete);

    connection.send("HEAD", &path, &[]).await;
    let reply = connection.reply(true).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-length"), Some("5000"));

    let reply = connection.get(&path).await;
    assert_eq!(
        (reply.status, reply.body.len(), reply.complete),
        (200, 5000, true)
    );

    let seen = harness.script.snapshot();
    assert_eq!(seen[0].headers["range"], "bytes=0-99");
    assert_eq!(seen[1].method, Method::HEAD);
    assert!(
        eventually(
            || harness.script.open() == 0 && harness.server.in_flight() == 0,
            WITHIN
        )
        .await
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn broken_upstream_bodies_end_the_client_response_quickly() {
    let harness = harness(None).await;
    let port = harness.server.port();
    for mode in ["short", "throw"] {
        let mut connection = Connection::open(port).await;
        let started = Instant::now();
        let reply = connection
            .get(&play(mode, "seg.ts", &upstream_url(mode, "seg.ts")))
            .await;
        assert_eq!(reply.status, 200, "{mode}");
        assert!(!reply.complete, "{mode}");
        assert!(reply.body.len() <= 500, "{mode}");
        assert!(started.elapsed() < WITHIN, "{mode}");
    }
    let mut connection = Connection::open(port).await;
    let reply = connection
        .get(&play("ok", "seg.ts", &upstream_url("full-1000", "seg.ts")))
        .await;
    assert!(reply.complete);
    assert!(
        eventually(
            || harness.script.open() == 0 && harness.server.in_flight() == 0,
            WITHIN
        )
        .await
    );
    let text = harness.output.logs();
    assert!(text.contains("reason=upstream_short_body"), "{text}");
    assert!(text.contains("reason=upstream_body_error"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_leaving_releases_the_upstream() {
    let harness = harness(None).await;
    let mut connection = Connection::open(harness.server.port()).await;
    connection
        .send(
            "GET",
            &play("lv", "seg.ts", &upstream_url("endless", "seg.ts")),
            &[],
        )
        .await;
    assert!(connection.fill().await);
    assert!(eventually(|| harness.script.open() == 1, WITHIN).await);
    drop(connection);
    assert!(
        eventually(
            || harness.script.open() == 0 && harness.server.in_flight() == 0,
            WITHIN
        )
        .await
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_mid_stream_drops_everything() {
    let harness = harness(None).await;
    let mut connection = Connection::open(harness.server.port()).await;
    connection
        .send(
            "GET",
            &play("sd", "seg.ts", &upstream_url("endless", "seg.ts")),
            &[],
        )
        .await;
    assert!(connection.fill().await);
    tokio::time::timeout(WITHIN, harness.server.stop())
        .await
        .unwrap_or_else(|_| panic!("stop hung"));
    let reply = tokio::time::timeout(Duration::from_secs(10), connection.read_reply(false))
        .await
        .unwrap_or_else(|_| panic!("client never saw the close"));
    assert!(!reply.complete);
    assert!(
        eventually(
            || harness.script.open() == 0 && harness.server.in_flight() == 0,
            WITHIN
        )
        .await
    );
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, harness.server.port()))
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reqwest_upstream_refuses_internal_targets() {
    let up = ReqwestUpstream::new(tls()).unwrap_or_else(|error| panic!("{error}"));
    for target in [
        "http://127.0.0.1/api/proxy/x.ts",
        "http://localhost:9/api/proxy/x.ts?sig=secret",
        "http://169.254.169.254/latest/meta-data",
        "http://10.0.0.5/api/proxy/x.ts",
        "http://[::1]/api/proxy/x.ts",
    ] {
        let request = UpstreamRequest {
            method: Method::GET,
            url: Url::parse(target).unwrap_or_else(|error| panic!("{error}")),
            headers: HeaderMap::new(),
        };
        match up.send(request).await {
            Ok(_) => panic!("{target} was not refused"),
            Err(error) => {
                assert_eq!(error.kind, "blocked_address", "{target}: {error}");
                assert!(
                    error.message.contains("blocked internal address"),
                    "{target}: {error}"
                );
                assert!(!error.message.contains("/api/proxy"), "{target}: {error}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_streams_through_the_real_http_client() {
    let stub = stub_origin().await;
    let up = ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", stub.addr)])
        .unwrap_or_else(|error| panic!("{error}"));
    let output = Capture::default();
    let (dependencies, stats, _) = dependencies(Arc::new(up), &output);
    let server = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let origin = format!("http://us1.vrcresolver.com:{}", stub.addr.port());
    let mut connection = Connection::open(server.port()).await;

    connection
        .send(
            "GET",
            &play(
                "rq",
                "video.mp4",
                &format!("{origin}/api/proxy/full/video.mp4"),
            ),
            &[("Cookie", "session=secret")],
        )
        .await;
    let reply = connection.reply(false).await;
    assert_eq!(
        (reply.status, reply.body.len(), reply.complete),
        (200, 50000, true)
    );
    assert_eq!(reply.header("content-type"), Some("video/mp4"));

    let mut connection = Connection::open(server.port()).await;
    let reply = connection
        .get(&play("rq", "x.ts", &format!("{origin}/api/proxy/hop/x.ts")))
        .await;
    assert_eq!((reply.status, reply.body.len()), (200, 50000));

    let mut connection = Connection::open(server.port()).await;
    let reply = connection
        .get(&play(
            "rq",
            "x.ts",
            &format!("{origin}/api/proxy/redirect/x.ts"),
        ))
        .await;
    assert_eq!(reply.status, 502);
    let text = output.logs();
    assert!(text.contains("blocked_address"), "{text}");
    assert!(text.contains("sent=502 reason=blocked_address"), "{text}");

    let heads = stub
        .heads
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    assert_eq!(heads.len(), 4, "{heads:?}");
    let first = heads[0].to_ascii_lowercase();
    assert!(first.contains("accept-encoding: identity"), "{first}");
    assert!(!first.contains("cookie"), "{first}");
    assert!(
        first.contains(&format!("host: us1.vrcresolver.com:{}", stub.addr.port())),
        "{first}"
    );
    assert!(eventually(|| stats.activity().upstream_relay_bytes == 100_000, WITHIN).await);
    server.stop().await;
}

const PAUSE_CHUNKS: usize = 256;
const PAUSE_CHUNK_BYTES: usize = 65_536;
const PAUSE_TOTAL_BYTES: usize = PAUSE_CHUNKS * PAUSE_CHUNK_BYTES;
static PAUSE_CHUNK: [u8; PAUSE_CHUNK_BYTES] = [b'p'; PAUSE_CHUNK_BYTES];

#[derive(Default)]
struct PausedUpstream {
    emitted: Arc<AtomicUsize>,
    open: Arc<AtomicUsize>,
}

struct PausedBody {
    remaining: usize,
    emitted: Arc<AtomicUsize>,
    _open: OpenGuard,
}

impl Stream for PausedBody {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.remaining == 0 {
            return Poll::Ready(None);
        }
        self.remaining -= 1;
        self.emitted.fetch_add(1, Ordering::SeqCst);
        Poll::Ready(Some(Ok(Bytes::from_static(&PAUSE_CHUNK))))
    }
}

impl Upstream for PausedUpstream {
    fn send(&self, _request: UpstreamRequest) -> Sending<'_> {
        let emitted = Arc::clone(&self.emitted);
        let open = Arc::clone(&self.open);
        Box::pin(async move {
            let mut headers = HeaderMap::new();
            headers.insert("content-type", HeaderValue::from_static("video/mp4"));
            headers.insert("content-length", HeaderValue::from(PAUSE_TOTAL_BYTES));
            Ok(UpstreamResponse {
                final_url: None,
                direct: false,
                status: StatusCode::OK,
                headers,
                body: Box::pin(PausedBody {
                    remaining: PAUSE_CHUNKS,
                    emitted,
                    _open: OpenGuard::new(&open),
                }),
            })
        })
    }
}

async fn wait_for_backpressure(upstream: &PausedUpstream) {
    let mut previous = 0usize;
    let mut stable = 0usize;
    for _ in 0..400 {
        tokio::task::yield_now().await;
        let current = upstream.emitted.load(Ordering::SeqCst);
        if current > 0 && current == previous {
            stable += 1;
            if stable >= 5 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        } else {
            previous = current;
            stable = 0;
            if current == 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
    }
    let emitted = upstream.emitted.load(Ordering::SeqCst);
    assert!(emitted > 0 && emitted < PAUSE_CHUNKS, "emitted={emitted}");
    assert_eq!(upstream.open.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn downstream_pause_past_idle_timeout_resumes_and_drop_cancels_promptly() {
    let upstream = Arc::new(PausedUpstream::default());
    let output = Capture::default();
    let (dependencies, _, _) = dependencies(Arc::<PausedUpstream>::clone(&upstream), &output);
    let server = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let path = play("pause", "video.mp4", &upstream_url("pause", "video.mp4"));

    let mut connection = Connection::open(server.port()).await;
    connection.send("GET", &path, &[]).await;
    let headers = connection.reply(true).await;
    assert_eq!(headers.status, 200);
    assert_eq!(
        headers.header("content-length"),
        Some(PAUSE_TOTAL_BYTES.to_string().as_str())
    );

    wait_for_backpressure(&upstream).await;

    tokio::time::pause();
    for _ in 0..45 {
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(upstream.open.load(Ordering::SeqCst), 1);
    assert_eq!(server.in_flight(), 1);
    assert!(!output.logs().contains("body_write_timeout"));
    tokio::time::resume();

    assert!(connection.buffer.iter().all(|byte| *byte == b'p'));
    let mut received = connection.buffer.len();
    connection.buffer.clear();
    let mut chunk = vec![0u8; PAUSE_CHUNK_BYTES];
    while received < PAUSE_TOTAL_BYTES {
        let count = tokio::time::timeout(WITHIN, connection.stream.read(&mut chunk))
            .await
            .unwrap_or_else(|_| {
                panic!("read after pause timed out at {received}/{PAUSE_TOTAL_BYTES}")
            })
            .unwrap_or_else(|error| panic!("read after pause failed: {error}"));
        assert!(
            count > 0,
            "stream closed early at {received}/{PAUSE_TOTAL_BYTES}"
        );
        assert!(chunk[..count].iter().all(|byte| *byte == b'p'));
        received += count;
    }
    assert_eq!(received, PAUSE_TOTAL_BYTES);
    assert!(
        eventually(
            || upstream.open.load(Ordering::SeqCst) == 0 && server.in_flight() == 0,
            WITHIN
        )
        .await
    );
    assert!(!output.logs().contains("body_write_timeout"));

    upstream.emitted.store(0, Ordering::SeqCst);
    let mut dropped = Connection::open(server.port()).await;
    dropped.send("GET", &path, &[]).await;
    let dropped_headers = dropped.reply(true).await;
    assert_eq!(dropped_headers.status, 200);
    wait_for_backpressure(&upstream).await;
    drop(dropped);

    assert!(
        eventually(
            || upstream.open.load(Ordering::SeqCst) == 0 && server.in_flight() == 0,
            WITHIN
        )
        .await
    );
    assert!(
        output.logs().contains("reason=client_disconnect"),
        "{}",
        output.logs()
    );
    server.stop().await;
}
