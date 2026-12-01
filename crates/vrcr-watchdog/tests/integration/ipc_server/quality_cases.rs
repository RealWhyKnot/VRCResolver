use super::*;
use vrcr_watchdog::diagnostics::ResolveDelivery;
use vrcr_watchdog::relay::hitch::TimingSample;

pub(super) const OTHER_URL: &str = "https://example.org/other";
const PLAYLIST: &str = "https://proxy.example/api/proxy/lazy-hls/wk_q/master.m3u8";
const FORMAT: &str = "(mp4/best)[height<=?1080][height>=?64][width>=?64]";

#[derive(Clone, Copy, Debug)]
pub(super) enum Followed {
    Nothing,
    MediaPlaylist,
    Segment,
}

pub(super) fn ask_line(id: &str, url: &str, player: &str, max_height: Option<i32>) -> String {
    let mut line = serde_json::json!({
        "action": "resolve", "id": id, "url": url, "player": player
    });
    if let Some(height) = max_height {
        line["maxHeight"] = height.into();
    }
    line.to_string()
}

pub(super) fn sent(mesh: &FakeMesh) -> Vec<(Option<Player>, Option<i32>)> {
    mesh.resolves()
        .iter()
        .map(|request| (request.player, request.max_height))
        .collect()
}

pub(super) fn served(token: &str, height: i32) -> Step {
    Step::Raw(Box::new(ResolveResponse {
        action: action::RESOLVED.to_owned(),
        url: Some(format!(
            "https://us1.vrcresolver.com/api/proxy/video.mp4?q={token}"
        )),
        resolved_height: Some(height),
        ..ResolveResponse::default()
    }))
}

fn relay_sample(play: &str, path: &str, target: &str, shape: Option<&str>) -> TimingSample {
    TimingSample {
        suppressed: false,
        recovery: false,
        retry_reason: None,
        request_id: format!("relay-{play}"),
        stream_id: "wk_q".to_owned(),
        player_status: 200,
        playlist_shape: shape.map(str::to_owned),
        method: "GET".to_owned(),
        local_path: format!("/play/{play}/{path}"),
        target_url: target.to_owned(),
        status: 200,
        header_ms: 10,
        total_ms: 20,
        bytes_sent: 408,
        media: None,
        lazy_state: None,
        lazy_wait_ms: -1,
        lazy_generator: None,
        failure: None,
        cf_ray: None,
    }
}

pub(super) fn earlier_play(
    ipc: &Ipc<FakeMesh>,
    play: &str,
    url: &str,
    ago: Duration,
    followed: Followed,
) {
    let at = SystemTime::now() - ago;
    let console = Console::sink();
    let request = ResolveRequest {
        id: play.to_owned(),
        url: url.to_owned(),
        player: Some(Player::AvPro),
        ..ResolveRequest::default()
    };
    let playback = &ipc.stats().playback;
    playback.resolving(&request, at, &console);
    playback.resolved(
        &request,
        &ResolveResponse {
            action: action::RESOLVED.to_owned(),
            id: request.id.clone(),
            url: Some(PLAYLIST.to_owned()),
            ..ResolveResponse::default()
        },
        ResolveDelivery {
            cached: false,
            retried: false,
            bytes: 0,
        },
        at,
        &console,
    );
    let master = relay_sample(
        play,
        "manifest.m3u8",
        PLAYLIST,
        Some("kind=master variants=3 bytes_in=400 bytes_out=408"),
    );
    playback.request(&master, "", at, &console);
    let next = match followed {
        Followed::Nothing => return,
        Followed::MediaPlaylist => relay_sample(
            play,
            "index.m3u8",
            &PLAYLIST.replace("master", "index"),
            Some("kind=media mode=vod segments=4"),
        ),
        Followed::Segment => relay_sample(
            play,
            "seg_000001.ts",
            &PLAYLIST.replace("master.m3u8", "seg_000001.ts"),
            None,
        ),
    };
    playback.request(&next, "", at + Duration::from_secs(1), &console);
}

fn avpro(height: i32) -> (Option<Player>, Option<i32>) {
    (Some(Player::AvPro), Some(height))
}

#[tokio::test]
async fn a_world_join_preload_then_sync_reload_keeps_the_requested_player_and_height() {
    for gap in [1, 4, 5, 6, 20, 60] {
        for height in [480, 720, 1080] {
            let hint = Arc::new(OgFallbackHint::default());
            let mesh = FakeMesh::always(resolved_step());
            let ipc = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
                .og_hint(Arc::clone(&hint))
                .build();
            ask(&ipc, &ask_line("preload", URL, "avpro", Some(height))).await;
            earlier_play(
                &ipc,
                "preload",
                URL,
                Duration::from_secs(gap),
                Followed::Nothing,
            );
            ask(&ipc, &ask_line("sync-reload", URL, "avpro", Some(height))).await;
            assert_eq!(
                sent(&mesh),
                vec![avpro(height); 2],
                "reload {gap}s after the preload at {height}p"
            );
            assert!(!hint.prefers_unity(URL), "{gap}s {height}p");
        }
    }
}

#[tokio::test]
async fn a_reload_keeps_avpro_whatever_the_earlier_play_fetched() {
    for followed in [
        Followed::Nothing,
        Followed::MediaPlaylist,
        Followed::Segment,
    ] {
        for ago in [6, 30, 120] {
            let hint = Arc::new(OgFallbackHint::default());
            let mesh = FakeMesh::always(resolved_step());
            let ipc = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
                .og_hint(Arc::clone(&hint))
                .build();
            earlier_play(&ipc, "earlier", URL, Duration::from_secs(ago), followed);
            ask(&ipc, &ask_line("reload", URL, "avpro", Some(1080))).await;
            assert_eq!(sent(&mesh), vec![avpro(1080)], "{followed:?} {ago}s ago");
            assert!(!hint.prefers_unity(URL), "{followed:?} {ago}s ago");
        }
    }
}

#[tokio::test]
async fn rapid_repeated_loads_keep_the_requested_player_and_height() {
    let hint = Arc::new(OgFallbackHint::default());
    let capture = crate::common::mesh::Capture::default();
    let mesh = FakeMesh::always(resolved_step());
    let ipc = Ipc::builder(Arc::clone(&mesh), capture.console(), Log::disabled())
        .og_hint(Arc::clone(&hint))
        .build();
    for load in 0..10u64 {
        let id = format!("load-{load}");
        ask(&ipc, &ask_line(&id, URL, "avpro", Some(1080))).await;
        earlier_play(
            &ipc,
            &id,
            URL,
            Duration::from_secs(6 + load),
            Followed::Nothing,
        );
    }
    assert_eq!(sent(&mesh), vec![avpro(1080); 10]);
    assert!(!hint.prefers_unity(URL));
    let logs = capture.logs();
    assert!(!logs.contains("Unity-compatible"), "{logs}");
    assert!(!logs.contains("next=unity"), "{logs}");
    assert_eq!(logs.matches("AVPro 1080p").count(), 10, "{logs}");
}

#[tokio::test]
async fn the_same_link_from_several_world_players_keeps_each_players_request() {
    let hint = Arc::new(OgFallbackHint::default());
    let mesh = FakeMesh::always(resolved_step());
    let ipc = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
        .og_hint(Arc::clone(&hint))
        .build();
    let players = [
        ("screen", "avpro", 1080, Player::AvPro),
        ("jukebox", "avpro", 720, Player::AvPro),
        ("background", "unity", 360, Player::Unity),
    ];
    let mut expected = Vec::new();
    for round in 0..3u64 {
        for (name, player, height, kind) in players {
            let id = format!("{name}-{round}");
            ask(&ipc, &ask_line(&id, URL, player, Some(height))).await;
            expected.push((Some(kind), Some(height)));
            earlier_play(
                &ipc,
                &id,
                URL,
                Duration::from_secs(10 + round),
                Followed::Nothing,
            );
        }
    }
    assert_eq!(sent(&mesh), expected);
    assert!(!hint.prefers_unity(URL));
}

#[tokio::test(start_paused = true)]
async fn a_retry_after_a_transient_server_error_keeps_the_requested_player_and_height() {
    let hint = Arc::new(OgFallbackHint::default());
    let mesh = FakeMesh::connected(vec![
        fallback_step(fallback::SERVER_UNREACHABLE),
        resolved_step(),
        Step::Fail,
        resolved_step(),
    ]);
    let ipc = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
        .og_hint(Arc::clone(&hint))
        .build();
    let mut line: Value = serde_json::from_str(&ask_line("first", URL, "avpro", Some(1080)))
        .expect("request line is JSON");
    line["vrchat_format_arg"] = FORMAT.into();
    earlier_play(
        &ipc,
        "preload",
        URL,
        Duration::from_secs(10),
        Followed::Nothing,
    );
    assert_eq!(ask(&ipc, &line.to_string()).await["url"], MESH_MEDIA);
    line["id"] = "after-error".into();
    assert_eq!(
        reason(&ask(&ipc, &line.to_string()).await),
        fallback::INTERNAL_ERROR
    );
    earlier_play(
        &ipc,
        "after-error",
        URL,
        Duration::from_secs(10),
        Followed::Nothing,
    );
    line["id"] = "reload".into();
    assert_eq!(ask(&ipc, &line.to_string()).await["url"], MESH_MEDIA);
    let requests = mesh.resolves();
    assert_eq!(requests.len(), 4);
    for request in &requests {
        assert_eq!(request.player, Some(Player::AvPro));
        assert_eq!(request.max_height, Some(1080));
        assert_eq!(request.vrchat_format_arg.as_deref(), Some(FORMAT));
    }
    assert!(!hint.prefers_unity(URL));
}

#[tokio::test]
async fn a_reload_after_the_watchdog_reconnects_keeps_the_requested_player_and_height() {
    let clock = ManualClock::at(SystemTime::now());
    let gate = Arc::new(HealthGate::new(
        health::DEFAULT_COOLDOWN,
        health::DEFAULT_VERDICT_TIMEOUT,
        clock.now(),
    ));
    let hint = Arc::new(OgFallbackHint::default());
    let mesh = FakeMesh::connected(vec![Step::Fail, Step::Fail, Step::Fail, resolved_step()]);
    let ipc = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
        .og_hint(Arc::clone(&hint))
        .health(Arc::clone(&gate))
        .build();
    for attempt in 0..3 {
        let id = format!("offline-{attempt}");
        let reply = ask(&ipc, &ask_line(&id, URL, "avpro", Some(1080))).await;
        assert_eq!(reason(&reply), fallback::INTERNAL_ERROR);
        earlier_play(&ipc, &id, URL, Duration::from_secs(10), Followed::Nothing);
    }
    let paused = ask(&ipc, &ask_line("paused", URL, "avpro", Some(1080))).await;
    assert_eq!(reason(&paused), og_reason::RESOLVER_UNHEALTHY);
    assert_eq!(mesh.resolves().len(), 3);
    clock.advance(health::DEFAULT_COOLDOWN + Duration::from_secs(1));
    let back = ask(&ipc, &ask_line("reconnected", URL, "avpro", Some(1080))).await;
    assert_eq!(back["url"], MESH_MEDIA);
    assert_eq!(sent(&mesh), vec![avpro(1080); 4]);
    assert!(!hint.prefers_unity(URL));
}

#[tokio::test]
async fn the_console_line_reports_the_height_that_was_served() {
    let dir = TempDir::new().expect("cache directory");
    let cache = Arc::new(ResolveCache::new(
        dir.path().join("resolve_cache.json"),
        vrcr_watchdog::clock::system(),
        Log::disabled(),
    ));
    let capture = crate::common::mesh::Capture::default();
    let mesh = FakeMesh::connected(vec![served("low", 360), served("full", 1080)]);
    let ipc = Ipc::builder(Arc::clone(&mesh), capture.console(), Log::disabled())
        .cache(cache)
        .build();
    ask(&ipc, &ask_line("fresh", URL, "avpro", Some(1080))).await;
    let text = capture.text();
    assert!(text.contains("360p, ready in"), "{text}");
    assert!(!text.contains("1080p"), "{text}");

    ask(&ipc, &ask_line("cached", URL, "avpro", Some(1080))).await;
    assert_eq!(mesh.resolves().len(), 1);
    let text = capture.text();
    assert_eq!(text.matches("360p, ready in").count(), 2, "{text}");
    assert!(!text.contains("1080p"), "{text}");

    ask(&ipc, &ask_line("other", OTHER_URL, "avpro", Some(1080))).await;
    let text = capture.text();
    assert_eq!(text.matches("1080p, ready in").count(), 1, "{text}");
    let logs = capture.logs();
    assert_eq!(logs.matches("AVPro 1080p").count(), 3, "{logs}");
}
