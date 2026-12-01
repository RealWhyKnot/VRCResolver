use super::quality_cases::{OTHER_URL, ask_line, sent, served};
use super::*;

fn temporary_cache(dir: &TempDir) -> Arc<ResolveCache> {
    Arc::new(ResolveCache::new(
        dir.path().join("resolve_cache.json"),
        vrcr_watchdog::clock::system(),
        Log::disabled(),
    ))
}

fn ipc_with_cache(mesh: &Arc<FakeMesh>, dir: &TempDir) -> Arc<Ipc<FakeMesh>> {
    Ipc::builder(Arc::clone(mesh), Console::sink(), Log::disabled())
        .cache(temporary_cache(dir))
        .build()
}

fn token(reply: &Value) -> &str {
    reply["url"]
        .as_str()
        .and_then(|url| url.rsplit_once("q="))
        .map_or("", |(_, token)| token)
}

#[tokio::test]
async fn a_unity_result_is_never_served_to_an_avpro_request_and_back() {
    let dir = TempDir::new().expect("cache directory");
    let mesh = FakeMesh::connected(vec![served("unity", 360), served("avpro", 720)]);
    let ipc = ipc_with_cache(&mesh, &dir);
    let unity = ask_line("u1", URL, "unity", Some(720));
    let avpro = ask_line("a1", URL, "avpro", Some(720));
    assert_eq!(token(&ask(&ipc, &unity).await), "unity");
    assert_eq!(token(&ask(&ipc, &avpro).await), "avpro");
    assert_eq!(token(&ask(&ipc, &unity.replace("u1", "u2")).await), "unity");
    assert_eq!(token(&ask(&ipc, &avpro.replace("a1", "a2")).await), "avpro");
    assert_eq!(
        sent(&mesh),
        vec![
            (Some(Player::Unity), Some(720)),
            (Some(Player::AvPro), Some(720))
        ]
    );
}

#[tokio::test]
async fn a_result_for_one_height_is_never_served_to_another_height() {
    let dir = TempDir::new().expect("cache directory");
    let mesh = FakeMesh::connected(vec![
        served("low", 360),
        served("full", 1080),
        served("mid", 720),
    ]);
    let ipc = ipc_with_cache(&mesh, &dir);
    let asks = [
        (360, "low"),
        (1080, "full"),
        (720, "mid"),
        (360, "low"),
        (1080, "full"),
        (720, "mid"),
    ];
    for (index, (height, expected)) in asks.into_iter().enumerate() {
        let id = format!("h{index}");
        let reply = ask(&ipc, &ask_line(&id, URL, "avpro", Some(height))).await;
        assert_eq!(token(&reply), expected, "{height}p ask {index}");
        assert_eq!(reply["id"], id);
    }
    assert_eq!(
        sent(&mesh),
        vec![
            (Some(Player::AvPro), Some(360)),
            (Some(Player::AvPro), Some(1080)),
            (Some(Player::AvPro), Some(720))
        ]
    );
}

#[tokio::test]
async fn an_uncapped_avpro_request_shares_only_the_logged_default_cap() {
    let dir = TempDir::new().expect("cache directory");
    let mesh = FakeMesh::connected(vec![served("low", 360), served("full", 1080)]);
    let ipc = ipc_with_cache(&mesh, &dir);
    assert_eq!(
        token(&ask(&ipc, &ask_line("low", URL, "avpro", Some(360))).await),
        "low"
    );
    for (id, height) in [("none", None), ("uhd", Some(2160)), ("full", Some(1080))] {
        let reply = ask(&ipc, &ask_line(id, URL, "avpro", height)).await;
        assert_eq!(token(&reply), "full", "{id}");
    }
    assert_eq!(
        sent(&mesh),
        vec![
            (Some(Player::AvPro), Some(360)),
            (
                Some(Player::AvPro),
                Some(vrcr_shared::wire::DEFAULT_MAX_HEIGHT)
            )
        ]
    );
}

#[tokio::test]
async fn a_different_format_argument_is_a_cache_miss() {
    let dir = TempDir::new().expect("cache directory");
    let mesh = FakeMesh::connected(vec![served("full", 1080), served("low", 360)]);
    let ipc = ipc_with_cache(&mesh, &dir);
    let mut line: Value =
        serde_json::from_str(&ask_line("f1", URL, "unity", None)).expect("request line is JSON");
    line["vrchat_format_arg"] = "(mp4/best)[height<=?1080]".into();
    assert_eq!(token(&ask(&ipc, &line.to_string()).await), "full");
    line["id"] = "f2".into();
    line["vrchat_format_arg"] = "(mp4/best)[height<=?360]".into();
    assert_eq!(token(&ask(&ipc, &line.to_string()).await), "low");
    line["id"] = "f3".into();
    line["vrchat_format_arg"] = "(mp4/best)[height<=?1080]".into();
    assert_eq!(token(&ask(&ipc, &line.to_string()).await), "full");
    assert_eq!(mesh.resolves().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_matching_request_is_answered_from_the_cache_without_a_server_round_trip() {
    let dir = TempDir::new().expect("cache directory");
    let mesh = FakeMesh::connected(vec![served("full", 1080), Step::Hang]);
    let ipc = ipc_with_cache(&mesh, &dir);
    assert_eq!(
        token(&ask(&ipc, &ask_line("first", URL, "avpro", Some(1080))).await),
        "full"
    );
    let started = Instant::now();
    let reply = ask(&ipc, &ask_line("again", URL, "avpro", Some(1080))).await;
    assert_eq!(token(&reply), "full");
    assert_eq!(reply["id"], "again");
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(mesh.resolves().len(), 1);
    assert_eq!(ipc.stats().activity().resolves_cache_hits, 1);
}

#[tokio::test]
async fn a_unity_routed_result_is_not_served_once_the_unity_route_ends() {
    let clock = ManualClock::at(SystemTime::now());
    let hint = Arc::new(OgFallbackHint::new(clock.now()));
    let dir = TempDir::new().expect("cache directory");
    let mesh = FakeMesh::connected(vec![
        served("unity", 360),
        served("other", 1080),
        served("avpro", 1080),
    ]);
    let ipc = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
        .cache(temporary_cache(&dir))
        .og_hint(Arc::clone(&hint))
        .build();
    assert_eq!(
        hint.record_non_avpro_rejection(URL),
        vrcr_watchdog::og_hint::Rejection::TryUnity
    );
    let routed = ask(&ipc, &ask_line("routed", URL, "avpro", Some(1080))).await;
    assert_eq!(token(&routed), "unity");
    let other = ask(&ipc, &ask_line("other", OTHER_URL, "avpro", Some(1080))).await;
    assert_eq!(token(&other), "other");
    clock.advance(vrcr_watchdog::og_hint::UNITY_ROUTE_TTL + Duration::from_secs(1));
    let after = ask(&ipc, &ask_line("after", URL, "avpro", Some(1080))).await;
    assert_eq!(token(&after), "avpro");
    assert_eq!(
        sent(&mesh),
        vec![
            (Some(Player::Unity), Some(1080)),
            (Some(Player::AvPro), Some(1080)),
            (Some(Player::AvPro), Some(1080))
        ]
    );
}
