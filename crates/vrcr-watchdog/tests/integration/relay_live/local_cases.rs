use vrcr_watchdog::local;

use super::*;

const BODY: &str = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nhttps://media.example/v.m3u8\n";

struct LocalHarness {
    server: RelayServer,
    script: Arc<Script>,
    activity: Arc<RelayActivity>,
    path: String,
    output: Capture,
}

async fn local_harness() -> LocalHarness {
    let script = Arc::new(Script::default());
    let output = Capture::default();
    let (dependencies, _, activity) = dependencies(Arc::<Script>::clone(&script), &output);
    let token = dependencies.manifests.insert(
        BODY.to_owned(),
        "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
    );
    let server = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    LocalHarness {
        server,
        script,
        activity,
        output,
        path: format!("{}{token}/{}", local::PATH_PREFIX, local::MANIFEST_NAME),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_manifest_is_served_without_going_upstream() {
    let local_harness = local_harness().await;
    let mut connection = Connection::open(local_harness.server.port()).await;
    for _ in 0..2 {
        let reply = connection.get(&local_harness.path).await;
        assert_eq!(reply.status, 200);
        assert_eq!(reply.header("content-type"), Some(local::MANIFEST_TYPE));
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        assert_eq!(String::from_utf8_lossy(&reply.body), BODY);
    }
    connection.send("HEAD", &local_harness.path, &[]).await;
    let reply = connection.reply(true).await;
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.header("content-length"),
        Some(BODY.len().to_string().as_str())
    );
    assert_eq!(reply.body.len(), 0);
    assert_eq!(local_harness.script.seen_urls(), Vec::<String>::new());
    assert!(eventually(|| local_harness.server.in_flight() == 0, WITHIN).await);
    let opened = format!(
        "http://localhost.youtube.com:{}{}",
        local_harness.server.port(),
        local_harness.path
    );
    assert_eq!(local_harness.activity.wedged_port(&opened), None);
    local_harness.server.stop().await;
    let text = local_harness.output.logs();
    assert_eq!(text.matches("playlist req=").count(), 1, "{text}");
    assert!(text.contains("kind=master mode=unknown segments=0 target_ms=0"));
    assert!(text.contains(&format!(
        "manifests=3 segments=0 other=0 bytes={}",
        BODY.len() * 2
    )));
    assert!(text.contains("ended=shutdown"));
    assert!(!text.contains("media.example/v.m3u8"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_and_cross_site_manifest_requests_are_turned_away() {
    let local_harness = local_harness().await;
    let mut connection = Connection::open(local_harness.server.port()).await;
    let unknown = format!("{}nope/{}", local::PATH_PREFIX, local::MANIFEST_NAME);
    assert_eq!(connection.get(&unknown).await.status, 404);
    connection
        .send(
            "GET",
            &local_harness.path,
            &[("Origin", "https://evil.example")],
        )
        .await;
    assert_eq!(connection.reply(false).await.status, 403);
    connection
        .send("POST", &local_harness.path, &[("Content-Length", "0")])
        .await;
    assert_eq!(connection.reply(false).await.status, 405);
    assert_eq!(local_harness.script.seen_urls(), Vec::<String>::new());
}
