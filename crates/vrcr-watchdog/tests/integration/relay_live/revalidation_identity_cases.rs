use super::*;

const PLAYLIST: &[u8] = b"#EXTM3U\n#EXTINF:2,\n/api/proxy/vary/nested/seg.ts\n#EXT-X-ENDLIST\n";
const MODIFIED: &str = "Sun, 29 Nov 2026 12:00:00 GMT";
const HLS: &str = "application/vnd.apple.mpegurl";
const MP4: &str = "video/mp4";
const UPSTREAM_TIMEOUT: Duration = Duration::from_millis(500);
const SEGMENT_RUN_UPSTREAM_TIMEOUT: Duration = Duration::from_secs(30);

async fn fixture(upstream_timeout: Duration) -> (RelayServer, String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("origin");
    let addr = listener.local_addr().expect("origin address");
    let refreshes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&refreshes);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let counted = Arc::clone(&counted);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buffer = [0; 4096];
                while !head.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let count = socket.read(&mut buffer).await.expect("read request");
                    if count == 0 {
                        return;
                    }
                    head.extend_from_slice(&buffer[..count]);
                }
                let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
                let path = head.split(' ').nth(1).expect("origin path");
                let is_split = matches!(
                    path,
                    "/api/proxy/vary/resource" | "/api/proxy/vary/date-only"
                );
                let validator_changed = path == "/api/proxy/vary/changed-validator"
                    && counted.fetch_add(1, Ordering::SeqCst) > 0;
                let playlist = validator_changed
                    || (is_split && head.contains(&format!("\r\naccept: {HLS}\r\n")));
                let tag = if playlist {
                    "\"raw-playlist\""
                } else {
                    "\"raw-media\""
                };
                let validator = if path == "/api/proxy/vary/date-only" {
                    String::new()
                } else {
                    format!("ETag: {tag}\r\n")
                };
                let body: &[u8] = if playlist { PLAYLIST } else { b"media" };
                let kind = if playlist { HLS } else { MP4 };
                let vary = if is_split { "Vary: Accept\r\n" } else { "" };
                let conditional = head.contains(&format!("\r\nif-none-match: {tag}\r\n"))
                    || head.contains(&format!(
                        "\r\nif-modified-since: {}\r\n",
                        MODIFIED.to_ascii_lowercase()
                    ));
                let part = if playlist && head.contains("\r\nrange: bytes=0-15\r\n") {
                    Some(0..16)
                } else if playlist && head.contains("\r\nrange: bytes=16-\r\n") {
                    Some(16..body.len())
                } else {
                    None
                };
                let mut response = if conditional {
                    format!(
                        "HTTP/1.1 304 Not Modified\r\n{validator}{vary}Connection: close\r\n\r\n"
                    )
                    .into_bytes()
                } else if let Some(part) = &part {
                    format!("HTTP/1.1 206 Partial Content\r\nContent-Type: {kind}\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\n{validator}Last-Modified: {MODIFIED}\r\n{vary}Connection: close\r\n\r\n", part.start, part.end - 1, body.len(), part.len()).into_bytes()
                } else {
                    if path == "/api/proxy/eviction/video.mp4"
                        && counted.fetch_add(1, Ordering::SeqCst) != 0
                    {
                        let _ =
                            tokio::time::timeout(Duration::from_secs(5), socket.read(&mut buffer))
                                .await;
                        return;
                    }
                    format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{validator}Last-Modified: {MODIFIED}\r\n{vary}Connection: close\r\n\r\n", body.len()).into_bytes()
                };
                if !conditional {
                    let selected = part.map_or(body, |part| &body[part]);
                    response.extend_from_slice(selected);
                }
                let _ = socket.write_all(&response).await;
            });
        }
    });
    let upstream =
        ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", addr)]).expect("upstream");
    let (dependencies, _, _) = dependencies(Arc::new(upstream), &Capture::default());
    let mut config = RelayConfig::http(0);
    config.timeout = Some(upstream_timeout);
    let relay = RelayServer::start(config, dependencies)
        .await
        .expect("relay");
    let base = format!("http://us1.vrcresolver.com:{}/api/proxy", addr.port());
    (relay, base, refreshes)
}

#[tokio::test]
async fn media_validator_survives_other_plays() {
    let (relay, base, refreshes) = fixture(SEGMENT_RUN_UPSTREAM_TIMEOUT).await;
    let mut player = Connection::open(relay.port()).await;
    let path = play(
        "original",
        "video.mp4",
        &format!("{base}/eviction/video.mp4"),
    );
    let original = player.get(&path).await;
    assert_eq!(
        (original.status, original.complete, original.body.as_slice()),
        (200, true, b"media".as_slice())
    );
    let tag = original.header("etag").expect("player's cached validator");
    let revalidate = [("If-None-Match", tag)];
    player.send("GET", &path, &revalidate).await;
    assert_eq!(player.reply(false).await.status, 304);
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
    for index in 0..256 {
        let segment = format!("seg-{index}.mp4");
        let path = play("another", &segment, &format!("{base}/segments/{segment}"));
        let reply = player.get(&path).await;
        assert_eq!(
            (reply.status, reply.complete, reply.body.as_slice()),
            (200, true, b"media".as_slice())
        );
    }
    player.send("GET", &path, &revalidate).await;
    let renewed = player.reply(false).await;
    let refreshes = refreshes.load(Ordering::SeqCst);
    relay.stop().await;
    assert_eq!(
        (renewed.status, renewed.complete, refreshes),
        (304, true, 1)
    );
}

#[tokio::test]
async fn media_date_cannot_validate_hls_variant() {
    let (relay, base, _) = fixture(UPSTREAM_TIMEOUT).await;
    let mut player = Connection::open(relay.port()).await;
    let path = play("negotiated", "resource", &format!("{base}/vary/resource"));
    let hls = [("Accept", HLS), ("If-Modified-Since", MODIFIED)];
    let partial_headers = [("Accept", HLS), ("Range", "bytes=0-15")];
    player.send("GET", &path, &partial_headers).await;
    let partial = player.reply(false).await;
    assert_eq!(
        (
            partial.status,
            partial.complete,
            partial.header("etag"),
            partial.body.as_slice()
        ),
        (206, true, Some("\"raw-playlist\""), &PLAYLIST[..16])
    );
    player.send("GET", &path, &hls).await;
    let control = player.reply(false).await;
    assert_eq!(
        (control.status, control.complete, control.header("etag")),
        (200, true, None)
    );
    let child = |reply: &Reply| {
        let uri = std::str::from_utf8(&reply.body)
            .expect("playlist")
            .lines()
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .expect("segment URI");
        local_child(&path, uri)
    };
    let segment = player.get(&child(&control)).await;
    assert_eq!(
        (segment.status, segment.complete, segment.body.as_slice()),
        (200, true, b"media".as_slice())
    );

    player.send("GET", &path, &partial_headers).await;
    let partial = player.reply(false).await;
    assert_eq!(
        (
            partial.status,
            partial.complete,
            partial.header("last-modified")
        ),
        (206, true, Some(MODIFIED))
    );
    let mut stored = partial.body;
    player
        .send("GET", &path, &[("Accept", HLS), ("Range", "bytes=16-")])
        .await;
    let tail = player.reply(false).await;
    assert_eq!(
        (
            tail.status,
            tail.complete,
            tail.header("etag"),
            tail.body.as_slice()
        ),
        (206, true, Some("\"raw-playlist\""), &PLAYLIST[16..])
    );
    stored.extend(tail.body);
    assert_eq!(stored, PLAYLIST);
    player.send("GET", &path, &[("Accept", MP4)]).await;
    let media = player.reply(false).await;
    assert_eq!(
        (
            media.status,
            media.complete,
            media.header("vary"),
            media.header("last-modified")
        ),
        (200, true, Some("Accept"), Some(MODIFIED))
    );
    player
        .send(
            "GET",
            &path,
            &[("Accept", MP4), ("If-Modified-Since", MODIFIED)],
        )
        .await;
    let media = player.reply(false).await;
    assert_eq!(
        (media.status, media.complete, media.header("etag")),
        (304, true, Some("\"raw-media\""))
    );

    player.send("GET", &path, &hls).await;
    let renewed = player.reply(false).await;
    let selected = if renewed.status == 304 {
        stored
    } else {
        renewed.body.clone()
    };
    let segment = player
        .get(&child(&Reply {
            status: renewed.status,
            complete: renewed.complete,
            headers: Vec::new(),
            body: selected,
        }))
        .await;
    relay.stop().await;
    assert_eq!(
        (
            renewed.status,
            renewed.complete,
            renewed.header("etag"),
            segment.status,
            segment.complete
        ),
        (200, true, None, 200, true)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retried_avpro_keeps_its_gateway_owner() {
    use super::end_to_end_cases::{shim_player_request, shim_request};
    use crate::common::mesh::{Mode, Options, Server, client_for, handler, policy, wait_until};
    use serde_json::json;
    use vrcr_shared::wire::{Player, action, fallback, feature};
    use vrcr_watchdog::emitted::EmittedUrls;
    use vrcr_watchdog::ipc::Ipc;
    use vrcr_watchdog::og_hint::OgFallbackHint;
    use vrcr_watchdog::resolve_cache::ResolveCache;

    const RETRIED: &str = "https://source.example/retried";
    const LATER: &str = "https://source.example/later";
    const CONTROL: &str = "https://source.example/control";
    const LATER_CONTROL: &str = "https://source.example/later-control";
    let origin = stub_origin().await;
    let target = format!(
        "http://us1.vrcresolver.com:{}/api/proxy/video.mp4?q=startup-fixture",
        origin.addr.port()
    );
    let mut options = Options::new(policy(|_| Mode::Accept));
    options.welcome = Arc::new(|_, _| {
        json!({
            "action": action::WELCOME,
            "protocol_version": 2,
            "node": "fixture",
            "features": [feature::PLAYBACK_FEEDBACK, feature::PLAYBACK_FEEDBACK_V2],
        })
        .to_string()
    });
    let target_for_reply = target.clone();
    options.on_resolve = handler(move |connection, id| {
        let response = if id == "retry-caller" {
            json!({
                "action": action::FALLBACK_NATIVE,
                "id": id,
                "reason": fallback::DISCOVERY_IN_PROGRESS,
                "retry_after_ms": 400,
            })
        } else {
            json!({"action": action::RESOLVED, "id": id, "url": target_for_reply})
        };
        async move { connection.text(response.to_string()) }
    });
    let websocket = Server::start(options).await;
    let fixture = client_for(&websocket, |_| {});
    fixture.client.start();
    wait_until(
        || fixture.client.server_protocol_version() == 2,
        5_000,
        "mesh welcome",
    )
    .await;
    let mesh = Arc::new(fixture.client.clone());
    let cache = Arc::new(ResolveCache::new(
        fixture.dir.path().join("resolve_cache.json"),
        clock::system(),
        Log::disabled(),
    ));
    let hint = Arc::new(OgFallbackHint::default());
    let emitted = Arc::new(EmittedUrls::default());
    let upstream = ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", origin.addr)])
        .expect("TCP upstream");
    let (mut dependencies, stats, _) = dependencies(Arc::new(upstream), &fixture.output);
    dependencies.policy = mesh.first_party();
    dependencies.recovery.failed = Some(vrcr_watchdog::relay::retry::route_failure_handler(
        Arc::clone(&cache),
        Arc::clone(&hint),
        Arc::clone(&emitted),
        fixture.output.console(),
    ));
    let relay = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .expect("relay");
    let ipc = Arc::new(
        Ipc::builder(Arc::clone(&mesh), fixture.output.console(), Log::disabled())
            .cache(Arc::clone(&cache))
            .og_hint(Arc::clone(&hint))
            .emitted(emitted)
            .first_party(mesh.first_party())
            .stats(Arc::clone(&stats))
            .build(),
    );

    let mut results = Vec::new();
    for (source, caller, later_source, later_caller) in [
        (CONTROL, "plain-caller", LATER_CONTROL, "later-control"),
        (RETRIED, "retry-caller", LATER, "later-caller"),
    ] {
        let avpro = shim_request(&ipc, caller, source).await;
        let unity = shim_player_request(&ipc, later_caller, later_source, Player::Unity).await;
        assert_eq!(avpro.id, caller);
        assert_eq!(avpro.url.as_deref(), Some(target.as_str()));
        assert_eq!(avpro.url, unity.url);
        assert!(!hint.should_prefer_og(source));
        assert!(!hint.should_prefer_og(later_source));
        let gateway = vrcr_shared::trust_gateway::build(
            &FirstPartyPolicy::default(),
            u32::from(relay.port()),
            &target,
            Some(&avpro.id),
            "http",
        )
        .expect("gateway");
        let url = Url::parse(&gateway).expect("gateway URL");
        let request = &url[url::Position::BeforePath..url::Position::AfterQuery];
        let reply = Connection::open(relay.port()).await.get(request).await;
        assert_eq!((reply.status, reply.complete), (403, true));
        assert!(eventually(|| relay.in_flight() == 0, WITHIN).await);
        results.push((
            stats.playback.source_for_path(url.path()),
            hint.should_prefer_og(source),
            hint.should_prefer_og(later_source),
        ));
    }
    assert_eq!(websocket.resolves().len(), 5);
    relay.stop().await;
    mesh.stop().await;
    assert_eq!(results[0], (Some(CONTROL.to_owned()), true, false));
    assert_eq!(results[1], (Some(RETRIED.to_owned()), true, false));
}

#[tokio::test]
async fn media_date_proof_is_scoped_to_the_request_headers() {
    assert_revalidation_rewrites_changed_playlist("date-only", MP4, HLS).await;
}

#[tokio::test]
async fn media_date_proof_rejects_a_changed_response_etag() {
    assert_revalidation_rewrites_changed_playlist("changed-validator", MP4, MP4).await;
}

async fn assert_revalidation_rewrites_changed_playlist(
    resource: &str,
    initial_accept: &str,
    renewed_accept: &str,
) {
    let (relay, base, _) = fixture(UPSTREAM_TIMEOUT).await;
    let mut player = Connection::open(relay.port()).await;
    let path = play("negotiated", "resource", &format!("{base}/vary/{resource}"));
    player
        .send("GET", &path, &[("Accept", initial_accept)])
        .await;
    let media = player.reply(false).await;
    assert_eq!(
        (media.status, media.complete, media.body.as_slice()),
        (200, true, b"media".as_slice())
    );
    player
        .send(
            "GET",
            &path,
            &[("Accept", renewed_accept), ("If-Modified-Since", MODIFIED)],
        )
        .await;
    let renewed = player.reply(false).await;
    assert_eq!(
        (renewed.status, renewed.complete, renewed.header("etag")),
        (200, true, None)
    );
    let uri = std::str::from_utf8(&renewed.body)
        .expect("playlist")
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .expect("segment URI");
    let segment = player.get(&local_child(&path, uri)).await;
    relay.stop().await;
    assert_eq!(
        (segment.status, segment.complete, segment.body.as_slice()),
        (200, true, b"media".as_slice())
    );
}
