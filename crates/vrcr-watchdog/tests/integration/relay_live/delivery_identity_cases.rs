use super::end_to_end_cases::{shim_player_request, shim_request, shim_request_with_format};
use super::*;
use crate::common::mesh::{Mode, Options, Server, client_for, handler, policy, wait_until};
use serde_json::{Value, json};
use vrcr_shared::wire::{Player, action, feature, feedback, og_reason};
use vrcr_watchdog::emitted::EmittedUrls;
use vrcr_watchdog::ipc::Ipc;
use vrcr_watchdog::mesh::MeshClient;
use vrcr_watchdog::monitoring::vrclog::{MonitorDependencies, VrcLogMonitor};
use vrcr_watchdog::og_hint::OgFallbackHint;
use vrcr_watchdog::resolve_cache::ResolveCache;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playback_contract_avpro_session_owns_attribution_and_recovery() {
    const AVPRO: &str = "https://source.example/avpro-owner";
    const UNITY: &str = "https://source.example/unity-owner";
    let origin = stub_origin().await;
    let target = format!(
        "http://us1.vrcresolver.com:{}/api/proxy/video.mp4?q=collision-fixture",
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
    let delivered = target.clone();
    options.on_resolve = handler(move |connection, id| {
        let response = json!({"action": action::RESOLVED, "id": id, "url": delivered});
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
    let cache_path = fixture.dir.path().join("resolve_cache.json");
    let cache = Arc::new(ResolveCache::new(
        cache_path.clone(),
        clock::system(),
        Log::disabled(),
    ));
    let hint = Arc::new(OgFallbackHint::default());
    let emitted = Arc::new(EmittedUrls::default());
    let upstream = ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", origin.addr)])
        .expect("TCP upstream");
    let (mut dependencies, stats, _) = dependencies(Arc::new(upstream), &fixture.output);
    dependencies.policy = mesh.first_party();
    let relay = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .expect("relay");
    let ipc = Arc::new(
        Ipc::builder(Arc::clone(&mesh), fixture.output.console(), Log::disabled())
            .cache(Arc::clone(&cache))
            .og_hint(Arc::clone(&hint))
            .emitted(Arc::clone(&emitted))
            .first_party(mesh.first_party())
            .stats(Arc::clone(&stats))
            .build(),
    );
    shim_request_with_format(
        &ipc,
        "avpro-other-height",
        AVPRO,
        Player::AvPro,
        "best[height<=720]",
    )
    .await;
    let avpro = shim_request(&ipc, "avpro-fill", AVPRO).await;
    let served = shim_request(&ipc, "avpro-cache-hit", AVPRO).await;
    assert_eq!(
        (served.action.as_str(), served.url.as_deref()),
        (action::RESOLVED, avpro.url.as_deref())
    );
    shim_player_request(&ipc, "avpro-unity-profile", AVPRO, Player::Unity).await;
    let unity = shim_player_request(&ipc, "unity-latest", UNITY, Player::Unity).await;
    assert_eq!(served.url, unity.url);
    assert_eq!(cache.count(), 4);
    assert_eq!(websocket.resolves().len(), 4);

    let gateway = vrcr_shared::trust_gateway::build(
        &FirstPartyPolicy::default(),
        u32::from(relay.port()),
        &target,
        Some(&served.id),
        "http",
    )
    .expect("gateway");
    let url = Url::parse(&gateway).expect("gateway URL");
    let request = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let mut player = Connection::open(relay.port()).await;
    let reply = player.get(request).await;
    assert_eq!(
        (reply.status, reply.complete, reply.body.len()),
        (200, true, 5000)
    );
    let attributed = stats.playback.source_for_path(url.path());

    let mut monitor_dependencies = MonitorDependencies::new(
        Arc::<MeshClient>::clone(&mesh),
        mesh.first_party(),
        fixture.output.console(),
        Log::disabled(),
    );
    monitor_dependencies.cache = Some(Arc::clone(&cache));
    monitor_dependencies.og_hint = Some(Arc::clone(&hint));
    monitor_dependencies.emitted = Some(emitted);
    monitor_dependencies.stats = Some(stats);
    let mut monitor = VrcLogMonitor::new(monitor_dependencies, fixture.dir.path().join("VRChat"));
    let now = SystemTime::now();
    monitor.process_text(
        &format!("[AVProVideo] Opening {gateway}\n[ProTV] Video Error: PlayerError {gateway}\n"),
        now,
    );
    let failure = || {
        websocket.record(|record| {
            record
                .texts
                .iter()
                .find(|(_, event)| event["kind"] == feedback::LOAD_FAILURE)
                .map(|(_, event)| event.clone())
        })
    };
    wait_until(|| failure().is_some(), 5_000, "session failure feedback").await;
    let event = failure().expect("feedback");
    assert_eq!(
        (
            attributed.as_deref(),
            hint.should_prefer_og(AVPRO),
            hint.should_prefer_og(UNITY),
            cache.count(),
            event["source_url"].as_str(),
            event["correlation_id"].as_str()
        ),
        (Some(AVPRO), true, false, 3, Some(AVPRO), Some("avpro-fill"))
    );
    cache.flush_now();
    let saved: Value =
        serde_json::from_slice(&tokio::fs::read(cache_path).await.expect("cache profiles"))
            .expect("cache document");
    let mut profiles = saved["entries"]
        .as_object()
        .expect("profiles")
        .values()
        .map(|entry| {
            (
                entry["url"].as_str().expect("source"),
                entry["player"].as_str().expect("player"),
                entry["format_arg"].as_str().expect("format"),
            )
        })
        .collect::<Vec<_>>();
    profiles.sort_unstable();
    assert_eq!(
        profiles,
        [
            (AVPRO, "avpro", "best[height<=720]"),
            (AVPRO, "unity", "best[height<=1080]"),
            (UNITY, "unity", "best[height<=1080]")
        ]
    );
    relay.stop().await;
    mesh.stop().await;
}

#[tokio::test]
async fn playback_contract_first_party_unity_delivery_arms_native() {
    let websocket = Server::start(Options::new(policy(|_| Mode::Accept))).await;
    let fixture = client_for(&websocket, |_| {});
    let mesh = Arc::new(fixture.client.clone());
    let hint = Arc::new(OgFallbackHint::default());
    let emitted = Arc::new(EmittedUrls::default());
    let (_, stats, _) = dependencies(
        Arc::new(ReqwestUpstream::with_overrides(tls(), &[]).expect("upstream")),
        &fixture.output,
    );
    let ipc = Arc::new(
        Ipc::builder(Arc::clone(&mesh), fixture.output.console(), Log::disabled())
            .og_hint(Arc::clone(&hint))
            .emitted(Arc::clone(&emitted))
            .first_party(mesh.first_party())
            .stats(Arc::clone(&stats))
            .build(),
    );
    let source = "https://us1.vrcresolver.com/api/proxy/video.mp4";
    let served = shim_player_request(&ipc, "unity-passthrough", source, Player::Unity).await;
    assert_eq!(
        (served.action.as_str(), served.url.as_deref()),
        (action::RESOLVED, Some(source))
    );
    assert!(!hint.prefers_unity(source));
    let gateway = vrcr_shared::trust_gateway::build(
        &FirstPartyPolicy::default(),
        8443,
        source,
        Some(&served.id),
        "http",
    )
    .expect("gateway");
    let mut monitor_dependencies = MonitorDependencies::new(
        Arc::<MeshClient>::clone(&mesh),
        mesh.first_party(),
        fixture.output.console(),
        Log::disabled(),
    );
    monitor_dependencies.og_hint = Some(Arc::clone(&hint));
    monitor_dependencies.emitted = Some(emitted);
    monitor_dependencies.stats = Some(stats);
    let mut monitor = VrcLogMonitor::new(monitor_dependencies, fixture.dir.path().join("VRChat"));
    monitor.process_text(
        &format!("[VideoTXL] Video error event: PlayerError {gateway}\n"),
        SystemTime::now(),
    );
    assert_eq!(
        (hint.should_prefer_og(source), hint.prefers_unity(source)),
        (true, false)
    );
    let next = shim_player_request(&ipc, "after-passthrough", source, Player::Unity).await;
    assert_eq!(
        (next.action.as_str(), next.reason.as_deref()),
        (action::FALLBACK_NATIVE, Some(og_reason::PRIOR_LOAD_FAILURE))
    );
    assert_eq!(websocket.resolves(), Vec::new());
}
