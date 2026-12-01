use super::*;
use vrcr_watchdog::emitted::EmittedUrls;

const PROXY: &str = "https://vrcresolver.com/api/proxy/manifest.m3u8?q=abc";

fn temporary_cache(dir: &TempDir) -> Arc<ResolveCache> {
    Arc::new(ResolveCache::new(
        dir.path().join("resolve_cache.json"),
        vrcr_watchdog::clock::system(),
        Log::disabled(),
    ))
}

fn live_step(validated: bool) -> Step {
    Step::Raw(Box::new(ResolveResponse {
        action: action::RESOLVED.to_owned(),
        url: Some(MESH_MEDIA.to_owned()),
        live: Some(true),
        delivery: Some("proxy".to_owned()),
        validated: Some(validated),
        ..ResolveResponse::default()
    }))
}

fn resolve_line(id: &str, url: &str) -> String {
    format!("{{\"action\":\"resolve\",\"id\":\"{id}\",\"url\":\"{url}\",\"player\":\"avpro\"}}")
}

#[tokio::test]
async fn an_unvalidated_live_answer_is_played_but_never_cached() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = temporary_cache(&dir);
    let mesh = FakeMesh::connected(vec![live_step(false), live_step(false)]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .cache(std::sync::Arc::clone(&cache))
    .build();
    let first = ask(&ipc, UNITY_720).await;
    assert_eq!(first["url"], MESH_MEDIA);
    assert_eq!(first["live"], true);
    assert_eq!(first["validated"], false);
    assert_eq!(cache.count(), 0);
    ask(&ipc, &UNITY_720.replace("probe1", "second")).await;
    assert_eq!(mesh.resolves().len(), 2);
}

#[tokio::test]
async fn a_validated_live_answer_is_cached() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = temporary_cache(&dir);
    let mesh = FakeMesh::connected(vec![live_step(true)]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .cache(std::sync::Arc::clone(&cache))
    .build();
    assert_eq!(ask(&ipc, UNITY_720).await["url"], MESH_MEDIA);
    assert_eq!(cache.count(), 1);
}

#[tokio::test]
async fn a_cached_answer_is_never_served_while_the_failure_hint_is_active() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = seeded_cache(&dir);
    let hint = Arc::new(OgFallbackHint::default());
    hint.record_load_failure(URL);
    let mesh = FakeMesh::connected(vec![resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .cache(std::sync::Arc::clone(&cache))
    .og_hint(hint)
    .build();
    let value = ask(&ipc, UNITY_720).await;
    assert_eq!(reason(&value), og_reason::PRIOR_LOAD_FAILURE);
    assert!(value["url"].is_null());
    assert_eq!(mesh.resolves().len(), 0);
}

fn relay_failure(reason: &str) -> vrcr_watchdog::relay::retry::RouteFailure {
    vrcr_watchdog::relay::retry::RouteFailure {
        source_url: Some(URL.to_owned()),
        target_url: CACHED_MEDIA.to_owned(),
        reason: reason.to_owned(),
    }
}

#[tokio::test]
async fn a_relay_gateway_error_retries_through_the_mesh_instead_of_native() {
    for status in ["http_502", "http_503", "http_504", "upstream_timeout"] {
        let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
        let cache = seeded_cache(&dir);
        let hint = Arc::new(OgFallbackHint::default());
        let failed = vrcr_watchdog::relay::retry::route_failure_handler(
            Arc::clone(&cache),
            Arc::clone(&hint),
            Arc::new(EmittedUrls::default()),
            Console::sink(),
        );
        failed(&relay_failure(status));
        let mesh = FakeMesh::connected(vec![resolved_step()]);
        let ipc = Ipc::builder(
            std::sync::Arc::clone(&mesh),
            Console::sink(),
            Log::disabled(),
        )
        .cache(std::sync::Arc::clone(&cache))
        .og_hint(hint)
        .build();
        let value = ask(&ipc, UNITY_720).await;
        assert_eq!(value["action"], action::RESOLVED, "{status}");
        assert_eq!(value["url"], MESH_MEDIA, "{status}");
        assert_eq!(mesh.resolves().len(), 1, "{status}");
    }
}

#[tokio::test]
async fn a_relay_refusal_still_sends_the_next_resolve_to_native() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = seeded_cache(&dir);
    let hint = Arc::new(OgFallbackHint::default());
    let failed = vrcr_watchdog::relay::retry::route_failure_handler(
        Arc::clone(&cache),
        Arc::clone(&hint),
        Arc::new(EmittedUrls::default()),
        Console::sink(),
    );
    failed(&relay_failure("http_403"));
    let mesh = FakeMesh::connected(vec![resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .cache(std::sync::Arc::clone(&cache))
    .og_hint(hint)
    .build();
    let value = ask(&ipc, UNITY_720).await;
    assert_eq!(reason(&value), og_reason::PRIOR_LOAD_FAILURE);
    assert_eq!(mesh.resolves().len(), 0);
}

#[tokio::test]
async fn first_party_playback_urls_pass_through_and_are_remembered() {
    let emitted = Arc::new(EmittedUrls::default());
    let mesh = FakeMesh::connected(vec![resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .emitted(std::sync::Arc::clone(&emitted))
    .build();
    let value = ask(&ipc, &resolve_line("fp1", PROXY)).await;
    assert_eq!(value["action"], action::RESOLVED);
    assert_eq!(value["url"], PROXY);
    assert_eq!(value["id"], "fp1");
    assert_eq!(mesh.resolves().len(), 0);
    let origin = emitted
        .origin_by_url(PROXY)
        .unwrap_or_else(|| panic!("remembered"));
    assert_eq!(origin.source_url, PROXY);
    assert_eq!(origin.correlation_id.as_deref(), Some("fp1"));
}

#[tokio::test]
async fn first_party_playback_urls_pass_through_despite_a_hint_or_a_paused_gate() {
    for url in [PROXY, "https://vrcresolver.com/api/proxy?q=abc"] {
        let hint = Arc::new(OgFallbackHint::default());
        hint.record_load_failure(url);
        let mesh = FakeMesh::connected(vec![]);
        let ipc = Ipc::builder(
            std::sync::Arc::clone(&mesh),
            Console::sink(),
            Log::disabled(),
        )
        .og_hint(hint)
        .health(open_gate(vrcr_watchdog::clock::system()))
        .build();
        let value = ask(&ipc, &resolve_line("fp2", url)).await;
        assert_eq!(value["action"], action::RESOLVED, "{url}");
        assert_eq!(value["url"], url);
        assert!(value["reason"].is_null(), "{value}");
        assert_eq!(mesh.resolves().len(), 0);
    }
}

#[tokio::test]
async fn first_party_unusable_or_disconnected_unity_delivery_stays_unserved() {
    use vrcr_watchdog::og_hint::Rejection;

    let hint = Arc::new(OgFallbackHint::default());
    let emitted = Arc::new(EmittedUrls::default());
    let ipc = Ipc::builder(
        FakeMesh::connected(vec![]),
        Console::sink(),
        Log::disabled(),
    )
    .og_hint(Arc::clone(&hint))
    .emitted(Arc::clone(&emitted))
    .build();
    let request = resolve_line("first-party-disconnected", PROXY).replace("avpro", "unity");
    let (mut client, mut server) = tokio::io::duplex(1024);
    client
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("request");
    drop(client);
    ipc.handle(&mut server).await;
    assert_eq!(hint.record_non_avpro_rejection(PROXY), Rejection::TryUnity);
    assert!(emitted.origin_by_id("first-party-disconnected").is_none());

    let unusable = "ftp://vrcresolver.com/api/proxy/video.mp4";
    let request = resolve_line("first-party-unusable", unusable).replace("avpro", "unity");
    ask(&ipc, &request).await;
    assert_eq!(
        hint.record_non_avpro_rejection(unusable),
        Rejection::TryUnity
    );
}

#[tokio::test]
async fn an_og_blocked_source_is_resolved_even_while_the_gate_is_paused() {
    let hint = Arc::new(OgFallbackHint::default());
    hint.record_load_failure(URL);
    hint.record_og_blocked(URL);
    let gate = open_gate(vrcr_watchdog::clock::system());
    let mesh = FakeMesh::connected(vec![resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .og_hint(std::sync::Arc::clone(&hint))
    .health(std::sync::Arc::clone(&gate))
    .build();
    assert_eq!(ask(&ipc, &resolve_line("b1", URL)).await["url"], MESH_MEDIA);
    assert_eq!(mesh.resolves().len(), 1);
    let other = "https://www.youtube.com/watch?v=zzzzzzzzzzz";
    assert_eq!(
        reason(&ask(&ipc, &resolve_line("b2", other)).await),
        og_reason::RESOLVER_UNHEALTHY
    );
    assert_eq!(mesh.resolves().len(), 1);
    assert!(gate.should_short_circuit(true, URL).0);
}

#[tokio::test]
async fn arming_records_the_hint_before_the_cache_is_evicted() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = temporary_cache(&dir);
    let cached_when_hint_ran = Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));
    let hint = {
        let cache = std::sync::Arc::clone(&cache);
        let seen = std::sync::Arc::clone(&cached_when_hint_ran);
        Arc::new(OgFallbackHint::new(Arc::new(move || {
            seen.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(cache.count());
            SystemTime::now()
        })))
    };
    let mesh = FakeMesh::connected(vec![resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .cache(std::sync::Arc::clone(&cache))
    .build();
    assert_eq!(ask(&ipc, &resolve_line("c1", URL)).await["url"], MESH_MEDIA);
    assert_eq!(cache.count(), 1);
    let (evicted, lease) = vrcr_watchdog::og_hint::arm(Some(&cache), Some(&hint), URL);
    assert_eq!((evicted, lease.is_some()), (1, true));
    let seen = cached_when_hint_ran
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    assert_eq!(seen.first(), Some(&1), "{seen:?}");
}

#[tokio::test]
async fn resolved_mesh_urls_map_back_to_the_request() {
    let emitted = Arc::new(EmittedUrls::default());
    let mesh = FakeMesh::connected(vec![resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .emitted(std::sync::Arc::clone(&emitted))
    .build();
    assert_eq!(ask(&ipc, &request("avpro", "")).await["url"], MESH_MEDIA);
    let origin = emitted
        .origin_by_url(MESH_MEDIA)
        .unwrap_or_else(|| panic!("remembered"));
    assert_eq!(origin.source_url, URL);
    assert_eq!(
        emitted
            .origin_by_id("x1")
            .map(|origin| origin.source_url)
            .as_deref(),
        Some(URL)
    );
}

#[tokio::test(start_paused = true)]
async fn cdn4_live_playlist_after_a_load_failure_goes_to_the_fallback_without_the_mesh() {
    let cdn4 = "https://live.cdn4.io/ttfcvr/index.m3u8";
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = temporary_cache(&dir);
    let hint = Arc::new(OgFallbackHint::default());
    let mesh = FakeMesh::connected(vec![resolved_step(), resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .cache(std::sync::Arc::clone(&cache))
    .og_hint(std::sync::Arc::clone(&hint))
    .build();
    assert_eq!(
        ask(&ipc, &resolve_line("a1", cdn4)).await["url"],
        MESH_MEDIA
    );
    assert_eq!(cache.count(), 1);
    let (evicted, lease) = vrcr_watchdog::og_hint::arm(Some(&cache), Some(&hint), cdn4);
    assert_eq!(evicted, 1);
    assert_eq!(lease, Some(Duration::from_secs(5 * 60)));
    assert_eq!(cache.count(), 0);
    for (id, extra) in [("a2", ""), ("a3", ",\"skip_native_hint\":true")] {
        let line = format!(
            "{{\"action\":\"resolve\",\"id\":\"{id}\",\"url\":\"{cdn4}\",\"player\":\"avpro\"{extra}}}"
        );
        assert_eq!(
            reason(&ask(&ipc, &line).await),
            og_reason::PRIOR_LOAD_FAILURE,
            "{id}"
        );
    }
    assert_eq!(mesh.resolves().len(), 1);
    assert!(hint.should_prefer_og(cdn4));
}

const MASTER_TARGET: &str = "https://proxy.example/api/proxy/lazy-hls/wk_x/master.m3u8";

fn master_served(ipc: &Ipc<FakeMesh>, console: &Console, ago: Duration) {
    let at = SystemTime::now() - ago;
    let request = ResolveRequest {
        id: "old-play".to_owned(),
        url: URL.to_owned(),
        player: Some(Player::AvPro),
        ..ResolveRequest::default()
    };
    let playback = &ipc.stats().playback;
    playback.resolving(&request, at, console);
    playback.resolved(
        &request,
        &ResolveResponse {
            action: action::RESOLVED.to_owned(),
            id: request.id.clone(),
            url: Some(MASTER_TARGET.to_owned()),
            ..ResolveResponse::default()
        },
        vrcr_watchdog::diagnostics::ResolveDelivery {
            cached: false,
            retried: false,
            bytes: 0,
        },
        at,
        console,
    );
    let sample = vrcr_watchdog::relay::hitch::TimingSample {
        suppressed: false,
        recovery: false,
        retry_reason: None,
        request_id: "relay-old".to_owned(),
        stream_id: "wk_x".to_owned(),
        player_status: 200,
        playlist_shape: Some("kind=master variants=1 bytes_in=400 bytes_out=408".to_owned()),
        method: "GET".to_owned(),
        local_path: "/play/old-play/manifest.m3u8".to_owned(),
        target_url: MASTER_TARGET.to_owned(),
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
    };
    playback.request(&sample, "", at, console);
}

#[tokio::test]
async fn a_source_whose_player_rejected_hls_is_requested_as_unity() {
    let hint = Arc::new(OgFallbackHint::default());
    assert_eq!(
        hint.record_non_avpro_rejection(URL),
        vrcr_watchdog::og_hint::Rejection::TryUnity
    );
    let capture = crate::common::mesh::Capture::default();
    let mesh = FakeMesh::connected(vec![resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        capture.console(),
        Log::disabled(),
    )
    .og_hint(Arc::clone(&hint))
    .build();
    let value = ask(&ipc, &request("avpro", ",\"maxHeight\":360")).await;
    assert_eq!(value["url"], MESH_MEDIA);
    let sent = mesh.resolves();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].player, Some(Player::Unity));
    assert_eq!(sent[0].max_height, Some(360));
    assert!(capture.logs().contains("reason=player_rejected_hls"));
    assert_eq!(
        hint.record_non_avpro_rejection(URL),
        vrcr_watchdog::og_hint::Rejection::Native(Some(Duration::from_secs(300)))
    );
}

#[tokio::test]
async fn a_failed_or_disconnected_unity_attempt_cannot_escalate_to_native() {
    let hint = Arc::new(OgFallbackHint::default());
    let mesh = FakeMesh::connected(vec![Step::Fail, resolved_step(), resolved_step()]);
    let ipc = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
        .og_hint(Arc::clone(&hint))
        .build();
    let request = request("avpro", "");
    let unity = vrcr_watchdog::og_hint::Rejection::TryUnity;
    assert_eq!(hint.record_non_avpro_rejection(URL), unity);
    assert_eq!(reason(&ask(&ipc, &request).await), fallback::INTERNAL_ERROR);
    assert_eq!(hint.record_non_avpro_rejection(URL), unity);
    let (mut client, mut server) = tokio::io::duplex(1024);
    client
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("request");
    drop(client);
    ipc.handle(&mut server).await;
    assert_eq!(hint.record_non_avpro_rejection(URL), unity);
    assert!(!hint.should_prefer_og(URL));
    let paused = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
        .og_hint(Arc::clone(&hint))
        .health(open_gate(vrcr_watchdog::clock::system()))
        .build();
    assert_eq!(
        reason(&ask(&paused, &request).await),
        og_reason::RESOLVER_UNHEALTHY
    );
    assert_eq!(hint.record_non_avpro_rejection(URL), unity);
    assert_eq!(ask(&ipc, &request).await["url"], MESH_MEDIA);
    assert_eq!(mesh.resolves().len(), 3);
    assert!(matches!(
        hint.record_non_avpro_rejection(URL),
        vrcr_watchdog::og_hint::Rejection::Native(Some(_))
    ));
    assert!(hint.should_prefer_og(URL));
}

#[tokio::test]
async fn a_world_reload_after_an_unfollowed_master_playlist_keeps_avpro_quality() {
    let hint = Arc::new(OgFallbackHint::default());
    let mesh = FakeMesh::connected(vec![resolved_step(), resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .og_hint(Arc::clone(&hint))
    .build();
    master_served(&ipc, &Console::sink(), Duration::from_secs(6));
    ask(&ipc, &request("avpro", ",\"maxHeight\":1080")).await;
    master_served(&ipc, &Console::sink(), Duration::from_secs(20));
    ask(&ipc, &request("avpro", ",\"maxHeight\":1080")).await;
    let sent = mesh.resolves();
    assert_eq!(sent.len(), 2);
    for request in &sent {
        assert_eq!(request.player, Some(Player::AvPro));
        assert_eq!(request.max_height, Some(1080));
    }
    assert!(!hint.prefers_unity(URL));
}

#[tokio::test]
async fn a_fresh_master_playlist_does_not_change_the_player() {
    let hint = Arc::new(OgFallbackHint::default());
    let capture = crate::common::mesh::Capture::default();
    let mesh = FakeMesh::connected(vec![resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        capture.console(),
        Log::disabled(),
    )
    .og_hint(Arc::clone(&hint))
    .build();
    master_served(&ipc, &capture.console(), Duration::from_secs(1));
    ask(&ipc, &request("avpro", "")).await;
    assert_eq!(mesh.resolves()[0].player, Some(Player::AvPro));
    assert!(!hint.prefers_unity(URL));
}

#[tokio::test]
async fn a_prior_load_failure_fallback_is_logged_as_a_fallback() {
    let hint = Arc::new(OgFallbackHint::default());
    hint.record_load_failure(URL);
    let capture = crate::common::mesh::Capture::default();
    let mesh = FakeMesh::connected(vec![resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        capture.console(),
        Log::disabled(),
    )
    .og_hint(hint)
    .build();
    let value = ask(&ipc, &request("avpro", "")).await;
    assert_eq!(reason(&value), og_reason::PRIOR_LOAD_FAILURE);
    let logs = capture.logs();
    assert!(logs.contains(
        "resolve fallback req=x1 kind=resolve host=example.com decision=fallback_native reason=prior_load_failure"
    ));
    assert!(!logs.contains("resolve failed"));
}

#[tokio::test]
async fn a_delivery_is_logged_only_after_the_reply_is_written() {
    let directory = TempDir::new().expect("temporary log directory");
    let path = directory.path().join("ipc.log");
    let log = Log::to_file(&path);
    let mesh = FakeMesh::connected(vec![live_step(true), live_step(true)]);
    let ipc = Ipc::builder(mesh, Console::sink(), log.clone()).build();
    let (mut client, mut server) = tokio::io::duplex(1024);
    client
        .write_all(format!("{}\n", resolve_line("gone-before-reply", URL)).as_bytes())
        .await
        .expect("request");
    drop(client);
    ipc.handle(&mut server).await;
    assert_eq!(
        ask(&ipc, &resolve_line("still-listening", URL)).await["action"],
        action::RESOLVED
    );
    log.close();
    let text = std::fs::read_to_string(path).expect("IPC log");
    let delivered: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("[ipc] resolved delivery"))
        .collect();
    let [line] = delivered.as_slice() else {
        panic!("one delivery line expected: {text}");
    };
    assert!(line.contains("id=still-listening"), "{line}");
}
