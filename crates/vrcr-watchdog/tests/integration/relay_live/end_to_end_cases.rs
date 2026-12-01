use super::*;
use crate::common::mesh::{Mode, Options, Server, client_for, handler, policy, wait_until};
use serde_json::{Value, json};
use vrcr_shared::profile;
use vrcr_shared::wire::{
    Player, ResolveRequest, ResolveResponse, action, fallback, feature, feedback, og_reason,
    to_line,
};
use vrcr_watchdog::emitted::EmittedUrls;
use vrcr_watchdog::ipc::Ipc;
use vrcr_watchdog::mesh::MeshClient;
use vrcr_watchdog::monitoring::vrclog::{MonitorDependencies, VrcLogMonitor};
use vrcr_watchdog::og_hint::OgFallbackHint;
use vrcr_watchdog::resolve_cache::ResolveCache;

const STARTUP_SOURCE: &str = "https://source.example/startup";
const HEALTHY_SOURCE: &str = "https://source.example/healthy";

pub(super) async fn shim_request(
    ipc: &Arc<Ipc<MeshClient>>,
    id: &str,
    source: &str,
) -> ResolveResponse {
    shim_player_request(ipc, id, source, Player::AvPro).await
}

pub(super) async fn shim_player_request(
    ipc: &Arc<Ipc<MeshClient>>,
    id: &str,
    source: &str,
    player: Player,
) -> ResolveResponse {
    shim_request_with_format(ipc, id, source, player, "best[height<=1080]").await
}

pub(super) async fn shim_request_with_format(
    ipc: &Arc<Ipc<MeshClient>>,
    id: &str,
    source: &str,
    player: Player,
    format: &str,
) -> ResolveResponse {
    let mut request = profile::wrapper_request(id.to_owned(), source, player, Some(format), false);
    request.wrapper_deadline_ms = Some(15_000);
    #[cfg(windows)]
    let (mut shim, server) = {
        use tokio::net::windows::named_pipe::ClientOptions;
        let name = format!("vrcresolver.contract.{}", uuid::Uuid::new_v4().simple());
        let server = ipc.serve(&name);
        let path = format!(r"\\.\pipe\{name}");
        let client = tokio::time::timeout(WITHIN, async {
            loop {
                if let Ok(client) = ClientOptions::new().open(&path) {
                    break client;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("Windows IPC pipe available");
        (client, server)
    };
    #[cfg(not(windows))]
    let (mut shim, mut watchdog) = tokio::io::duplex(16 * 1024);
    shim.write_all(&to_line(&request).expect("shim request"))
        .await
        .expect("pipe write");
    #[cfg(not(windows))]
    {
        ipc.handle(&mut watchdog).await;
        drop(watchdog);
    }
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut response = String::new();
    tokio::time::timeout(WITHIN, BufReader::new(shim).read_line(&mut response))
        .await
        .expect("bounded pipe response")
        .expect("pipe response");
    #[cfg(windows)]
    {
        server.abort();
        let _ = server.await;
    }
    serde_json::from_str(&response).expect("one resolve response")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playback_contract_shim_mesh_and_relay_keep_recovery_on_the_failed_play() {
    let origin = stub_origin().await;
    let failing_target = format!(
        "http://us1.vrcresolver.com:{}/api/proxy/video.mp4?q=startup-fixture",
        origin.addr.port()
    );
    let healthy_target = format!(
        "http://us1.vrcresolver.com:{}/api/proxy/video.mp4?q=healthy-fixture",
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
    let broken = failing_target.clone();
    let working = healthy_target.clone();
    options.on_resolve = handler(move |connection, id| {
        let response = match id.as_str() {
            "startup-caller" => {
                json!({"action": action::FALLBACK_NATIVE, "id": id, "reason": fallback::DISCOVERY_IN_PROGRESS, "retry_after_ms": 400})
            }
            "healthy-caller" => json!({"action": action::RESOLVED, "id": id, "url": working}),
            "unity-following-avpro" | "unity-first" | "unity-sibling" => {
                json!({"action": action::RESOLVED, "id": id, "url": working.replace("healthy-fixture", "collision-fixture")})
            }
            _ => json!({"action": action::RESOLVED, "id": id, "url": broken}),
        };
        async move { connection.text(response.to_string()) }
    });
    let mesh_server = Server::start(options).await;
    let fixture = client_for(&mesh_server, |_| {});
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
    let (mut dependencies, stats, activity) = dependencies(Arc::new(upstream), &fixture.output);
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
    std::fs::write(
        fixture.dir.path().join("relay_port.txt"),
        relay.port().to_string(),
    )
    .expect("published relay port");
    let ipc = Arc::new(
        Ipc::builder(Arc::clone(&mesh), fixture.output.console(), Log::disabled())
            .cache(Arc::clone(&cache))
            .og_hint(Arc::clone(&hint))
            .emitted(Arc::clone(&emitted))
            .first_party(mesh.first_party())
            .stats(Arc::clone(&stats))
            .build(),
    );

    let startup = shim_request(&ipc, "startup-caller", STARTUP_SOURCE).await;
    let healthy = shim_request(&ipc, "healthy-caller", HEALTHY_SOURCE).await;
    assert_eq!(startup.id, "startup-caller");
    assert_eq!(startup.url.as_deref(), Some(failing_target.as_str()));
    assert_eq!(healthy.url.as_deref(), Some(healthy_target.as_str()));
    let attempts = mesh_server.record(|record| {
        record
            .request_json
            .iter()
            .map(|frame| serde_json::from_str::<ResolveRequest>(frame).expect("mesh resolve frame"))
            .collect::<Vec<_>>()
    });
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[0].id, startup.id);
    assert_ne!(attempts[1].id, startup.id);
    assert_eq!(
        attempts[1].correlation_id.as_deref(),
        Some(startup.id.as_str())
    );
    assert_eq!(attempts[1].max_height, Some(1080));
    assert_eq!(attempts[1].player, Some(Player::AvPro));
    assert_eq!(cache.count(), 2);

    let wrap = |target: &str| {
        vrcr_shared::trust_gateway::wrap_for_relay(
            &FirstPartyPolicy::default(),
            fixture.dir.path(),
            target,
            |_| true,
        )
    };
    let startup_url = wrap(&failing_target);
    let healthy_url = wrap(&healthy_target);
    let paths = [
        Url::parse(&startup_url).expect("startup relay URL"),
        Url::parse(&healthy_url).expect("healthy relay URL"),
    ];
    let targets = paths
        .each_ref()
        .map(|url| format!("{}?{}", url.path(), url.query().expect("play target")));
    assert_eq!(
        vrcr_shared::trust_gateway::extract_target(&startup_url).as_deref(),
        Some(failing_target.as_str())
    );
    let mut vrchat = Connection::open(relay.port()).await;
    vrchat
        .send("GET", &targets[1], &[("Range", "bytes=0-99")])
        .await;
    let ranged = vrchat.reply(false).await;
    assert_eq!(ranged.status, 206);
    assert_eq!(ranged.header("content-range"), Some("bytes 0-99/5000"));
    assert_eq!(ranged.body, [b'r'; 100]);
    assert!(ranged.complete);
    vrchat.send("HEAD", &targets[0], &[]).await;
    let head = vrchat.reply(true).await;
    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-length"), Some("5000"));
    assert_eq!(head.body, Vec::<u8>::new());
    assert!(!activity.get_since(&startup_url, SystemTime::UNIX_EPOCH));

    let mut monitor_dependencies = MonitorDependencies::new(
        Arc::<MeshClient>::clone(&mesh),
        mesh.first_party(),
        fixture.output.console(),
        Log::disabled(),
    );
    monitor_dependencies.cache = Some(Arc::clone(&cache));
    monitor_dependencies.og_hint = Some(Arc::clone(&hint));
    monitor_dependencies.emitted = Some(Arc::clone(&emitted));
    monitor_dependencies.stats = Some(stats);
    let mut monitor = VrcLogMonitor::new(monitor_dependencies, fixture.dir.path().join("VRChat"));
    let now = SystemTime::now();
    monitor.process_text(
        &format!("[AVProVideo] Opening {}\n[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1280x720@30.00)\n", healthy.url.as_deref().expect("healthy URL")),
        now,
    );
    assert!(!monitor.stall_armed());
    monitor.process_text(&format!("[AVProVideo] Opening {startup_url}\n[AVProVideo] Using playback path: MF-MediaEngine-Hardware (0x0@0.00)\n"), now);
    assert!(monitor.stall_armed());
    assert_eq!(vrchat.get(&targets[0]).await.status, 403);
    assert!(activity.get_since(&startup_url, now));
    wait_until(
        || hint.should_prefer_og(STARTUP_SOURCE),
        5_000,
        "startup route failure",
    )
    .await;
    assert_eq!(cache.source_url_for_resolved(&failing_target), None);
    assert_eq!(
        cache.source_url_for_resolved(&healthy_target).as_deref(),
        Some(HEALTHY_SOURCE)
    );
    assert!(!hint.should_prefer_og(HEALTHY_SOURCE));
    monitor.process_text(
        "[AVProVideo] Error: Loading failed\n",
        now + Duration::from_secs(1),
    );
    assert!(!monitor.stall_armed());
    let failure = || {
        mesh_server.record(|record| {
            record
                .texts
                .iter()
                .map(|(_, event)| event)
                .find(|event| event["kind"] == feedback::LOAD_FAILURE)
                .cloned()
        })
    };
    wait_until(|| failure().is_some(), 5_000, "mesh load failure feedback").await;
    let event: Value = failure().expect("load failure feedback");
    assert_eq!(event["url"], failing_target);
    assert_eq!(event["source_url"], STARTUP_SOURCE);
    assert_eq!(event["correlation_id"], "startup-caller");

    let next = shim_request(&ipc, "startup-next", STARTUP_SOURCE).await;
    assert_eq!(next.id, "startup-next");
    assert_eq!(next.action, action::FALLBACK_NATIVE);
    assert_eq!(next.reason.as_deref(), Some(og_reason::PRIOR_LOAD_FAILURE));
    let hit = shim_request(&ipc, "healthy-next", HEALTHY_SOURCE).await;
    assert_eq!(hit.id, "healthy-next");
    assert_eq!(hit.url, healthy.url);
    assert_eq!(mesh_server.resolves().len(), 3);
    let seen = origin.heads.lock().expect("TCP origin requests").clone();
    assert_eq!(seen.len(), 3);
    assert!(
        seen[0]
            .to_ascii_lowercase()
            .contains("\r\nrange: bytes=0-99\r\n")
    );
    assert_eq!(
        seen.iter()
            .map(|request| request.lines().next().expect("HTTP request line"))
            .collect::<Vec<_>>(),
        [
            "GET /api/proxy/video.mp4?q=healthy-fixture HTTP/1.1",
            "HEAD /api/proxy/video.mp4?q=startup-fixture HTTP/1.1",
            "GET /api/proxy/video.mp4?q=startup-fixture HTTP/1.1",
        ]
    );

    const UNITY_SOURCE: &str = "https://source.example/unity";
    let sibling = shim_request_with_format(
        &ipc,
        "unity-sibling",
        UNITY_SOURCE,
        Player::Unity,
        "best[height<=720]",
    )
    .await;
    let first = shim_player_request(&ipc, "unity-first", UNITY_SOURCE, Player::Unity).await;
    let current = shim_player_request(&ipc, "unity-current", UNITY_SOURCE, Player::Unity).await;
    let avpro = shim_request(&ipc, "unity-following-avpro", UNITY_SOURCE).await;
    assert_eq!(first.url, current.url);
    assert_eq!(avpro.url, current.url);
    assert_eq!(sibling.url, current.url);
    let gateway = |response: &ResolveResponse| {
        vrcr_shared::trust_gateway::build(
            &FirstPartyPolicy::default(),
            u32::from(relay.port()),
            response.url.as_deref().expect("Unity URL"),
            Some(&response.id),
            "http",
        )
        .expect("Unity gateway URL")
    };
    let old_url = gateway(&first);
    let current_url = gateway(&current);
    let avpro_url = gateway(&avpro);
    assert_ne!(avpro_url, old_url);
    assert_ne!(avpro_url, current_url);
    assert_ne!(old_url, current_url);
    let owns = |resolved: &ResolveResponse| {
        cache.source_url_for_resolved(resolved.url.as_deref().expect("resolved playback URL"))
    };
    assert_eq!(owns(&avpro).as_deref(), Some(UNITY_SOURCE));
    assert_eq!(owns(&current).as_deref(), Some(UNITY_SOURCE));
    monitor.process_text(
        &format!("[AVProVideo] Opening {avpro_url}\n[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1280x720@30.00)\n"),
        SystemTime::now(),
    );
    assert!(!monitor.stall_armed());
    let sibling_url = gateway(&sibling);
    for played in [&sibling_url, &old_url, &current_url, &avpro_url] {
        let played = Url::parse(played).expect("separate gateway URL");
        let target = &played[url::Position::BeforePath..url::Position::AfterQuery];
        let reply = vrchat.get(target).await;
        assert_eq!(
            (reply.status, reply.complete, reply.body.len()),
            (200, true, 5000)
        );
    }
    let cached = cache.count();
    for stale in [&old_url, &sibling_url] {
        monitor.process_text(
            &format!("[VideoTXL] Video error event: PlayerError {stale}\n"),
            SystemTime::now(),
        );
    }
    assert_eq!(cache.count(), cached);
    assert!(!hint.should_prefer_og(UNITY_SOURCE));
    assert_eq!(owns(&current).as_deref(), Some(UNITY_SOURCE));
    monitor.process_text(
        &format!("[VideoTXL] Video error event: PlayerError {current_url}\n"),
        SystemTime::now(),
    );
    assert!(hint.should_prefer_og(UNITY_SOURCE));
    assert_eq!(cache.count(), cached - 1);
    assert_eq!(owns(&avpro).as_deref(), Some(UNITY_SOURCE));
    monitor.process_text(
        &format!("[VideoTXL] Video error event: PlayerError {current_url}\n"),
        SystemTime::now(),
    );
    assert_eq!(cache.count(), cached - 1);
    assert_eq!(owns(&avpro).as_deref(), Some(UNITY_SOURCE));
    let unity_feedback = || {
        mesh_server.record(|record| {
            record
                .texts
                .iter()
                .filter(|(_, event)| {
                    event["kind"] == feedback::LOAD_FAILURE && event["source_url"] == UNITY_SOURCE
                })
                .map(|(_, event)| event["correlation_id"].clone())
                .collect::<Vec<_>>()
        })
    };
    wait_until(|| !unity_feedback().is_empty(), 5_000, "Unity feedback").await;
    cache.flush_now();
    let saved: Value = serde_json::from_slice(
        &tokio::fs::read(fixture.dir.path().join("resolve_cache.json"))
            .await
            .expect("persisted candidates"),
    )
    .expect("resolve cache document");
    let mut profiles = saved["entries"]
        .as_object()
        .expect("cached profiles")
        .values()
        .filter(|entry| entry["url"] == UNITY_SOURCE)
        .map(|entry| {
            (
                entry["player"].as_str().expect("player profile"),
                entry["format_arg"].as_str().expect("format profile"),
            )
        })
        .collect::<Vec<_>>();
    profiles.sort_unstable();
    assert_eq!(
        profiles,
        [
            ("avpro", "best[height<=1080]"),
            ("unity", "best[height<=720]")
        ]
    );
    assert_eq!(unity_feedback(), [json!("unity-first")]);
    relay.stop().await;
    mesh.stop().await;
}
