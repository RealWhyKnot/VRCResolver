use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thirty_back_to_back_plays_share_one_connection() {
    let harness = harness(None).await;
    let mut connection = Conn::open(harness.server.port()).await;
    for index in 0..30 {
        let reply = connection
            .get(&play(
                &format!("p{index}"),
                "video.mp4",
                &upstream_url("full-20000", "video.mp4"),
            ))
            .await;
        assert_eq!(
            (reply.status, reply.body.len(), reply.complete),
            (200, 20000, true),
            "play {index}"
        );
    }
    assert_eq!(harness.script.seen_urls().len(), 30);
    assert!(
        eventually(
            || harness.script.open() == 0 && harness.server.in_flight() == 0,
            WITHIN
        )
        .await
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn perf_window_counts_relay_traffic_only_when_enabled() {
    let harness = harness(None).await;
    let mut connection = Conn::open(harness.server.port()).await;
    let reply = connection
        .get(&play(
            "perf0",
            "manifest.m3u8",
            &upstream_url("hls", "index.m3u8"),
        ))
        .await;
    assert_eq!(reply.status, 200);
    assert!(eventually(|| harness.server.in_flight() == 0, WITHIN).await);
    assert!(!harness.stats.perf.take().is_active());

    harness.stats.perf.enable();
    let reply = connection
        .get(&play(
            "perf1",
            "manifest.m3u8",
            &upstream_url("hls", "index.m3u8"),
        ))
        .await;
    let text = String::from_utf8(reply.body).unwrap_or_else(|error| panic!("{error}"));
    let segments: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .collect();
    for seg in &segments {
        let reply = connection
            .get(&local_child("/play/perf1/manifest.m3u8", seg))
            .await;
        assert_eq!(reply.status, 200, "{seg}");
    }
    connection
        .send(
            "HEAD",
            &local_child("/play/perf1/manifest.m3u8", segments[0]),
            &[],
        )
        .await;
    assert_eq!(connection.reply(true).await.status, 200);
    assert!(eventually(|| harness.server.in_flight() == 0, WITHIN).await);
    let mut snap = harness.stats.perf.take();
    assert_eq!(snap.relay_requests, 4);
    assert_eq!(snap.relay_errors, 0);
    assert!(snap.relay_bytes >= 3000, "{}", snap.relay_bytes);
    assert_eq!(
        snap.segment_total.spread().map(|spread| spread.count),
        Some(3)
    );
    assert_eq!(
        snap.segment_header.spread().map(|spread| spread.count),
        Some(3)
    );
    assert_eq!(
        snap.manifest_total.spread().map(|spread| spread.count),
        Some(1)
    );
    assert!(!harness.stats.perf.take().is_active());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn https_without_a_certificate_refuses_to_start() {
    let out = Capture::default();
    let (deps, _, _) = deps(Arc::new(Script::default()), &out);
    let mut cfg = RelayConfig::http(0);
    cfg.scheme = "https".to_owned();
    assert!(RelayServer::start(cfg, deps).await.is_err());
    assert!(
        out.logs().contains("no certificate loaded"),
        "{}",
        out.logs()
    );
}
