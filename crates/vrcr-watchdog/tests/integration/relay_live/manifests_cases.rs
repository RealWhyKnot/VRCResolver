use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hls_manifest_then_every_segment() {
    let harness = harness(None).await;
    let mut connection = Connection::open(harness.server.port()).await;
    let reply = connection
        .get(&play(
            "hls1",
            "manifest.m3u8",
            &upstream_url("hls", "index.m3u8"),
        ))
        .await;
    assert_eq!(reply.status, 200);
    assert!(reply.complete);
    assert_eq!(
        reply.header("content-type"),
        Some("application/vnd.apple.mpegurl")
    );
    assert_eq!(reply.header("content-length"), None);
    let text = String::from_utf8(reply.body).unwrap_or_else(|error| panic!("{error}"));
    let segments: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .collect();
    assert_eq!(segments.len(), 3, "{text}");
    for segment in &segments {
        let reply = connection
            .get(&local_child("/play/hls1/manifest.m3u8", segment))
            .await;
        assert_eq!(
            (reply.status, reply.body.len(), reply.complete),
            (200, 1000, true),
            "{segment}"
        );
    }
    let urls = harness.script.seen_urls();
    assert_eq!(
        urls,
        vec![
            upstream_url("hls", "index.m3u8"),
            upstream_url("hls", "seg_000001.ts?playback_id=t"),
            upstream_url("hls", "seg_000002.ts?playback_id=t"),
            upstream_url("hls", "seg_000003.ts"),
        ]
    );
    assert!(harness.server.remembered_bases() >= 1);
    assert!(
        eventually(
            || harness.script.open() == 0 && harness.server.in_flight() == 0,
            WITHIN
        )
        .await
    );
}

#[tokio::test]
async fn redirected_manifest_children_use_the_final_directory() {
    let origin = stub_origin().await;
    let upstream = ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", origin.addr)])
        .expect("upstream");
    let (dependencies, _, _) = dependencies(Arc::new(upstream), &Capture::default());
    let server = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .expect("relay");
    let target = format!(
        "http://us1.vrcresolver.com:{}/api/proxy/redirect/index.m3u8",
        origin.addr.port()
    );
    let path = play("redirected", "index.m3u8", &target);
    let mut client = Connection::open(server.port()).await;
    let manifest = client.get(&path).await;
    assert_eq!(manifest.status, 200);
    assert!(manifest.complete);
    let text = std::str::from_utf8(&manifest.body).expect("playlist");
    let child = text
        .lines()
        .find(|line| !line.starts_with('#') && !line.is_empty())
        .expect("child");
    let child = local_child(&path, child);
    client.send("HEAD", &path, &[("Range", "bytes=0-15")]).await;
    let headers = client.reply(true).await;
    assert_eq!(headers.status, 200);
    assert_eq!(headers.body, Vec::<u8>::new());
    assert_eq!(headers.header("etag"), None);
    assert_eq!(headers.header("content-length"), None);
    assert_eq!(manifest.header("etag"), None);
    client
        .send("GET", &path, &[("If-None-Match", "\"fixture\"")])
        .await;
    let cached = client.reply(false).await;
    assert_eq!((cached.status, cached.complete), (200, true));
    assert_eq!(cached.header("etag"), None);
    assert_eq!(cached.body, manifest.body);
    let child = client.get(&child).await;
    assert_eq!(child.status, 200);
    assert_eq!(child.body, b"media");
    assert!(child.complete);
    server.stop().await;
    {
        let heads = origin.heads.lock().expect("request heads");
        assert_eq!(heads.len(), 9);
        assert!(heads[3].starts_with("HEAD /api/proxy/hls/index.m3u8 HTTP/1.1"));
        assert!(
            heads[5]
                .to_ascii_lowercase()
                .contains("\r\nif-none-match: \"fixture\"\r\n")
        );
        assert!(heads[7].starts_with("GET /api/proxy/hls/index.m3u8 HTTP/1.1"));
        assert!(!heads[7].to_ascii_lowercase().contains("\r\nif-none-match:"));
        assert!(heads[8].starts_with("GET /api/proxy/hls/seg.ts?q=fixture HTTP/1.1"));
        drop(heads);
    }
}

#[tokio::test]
async fn partial_manifest_bytes_and_range_headers_pass_through_together() {
    let origin = stub_origin().await;
    let upstream = ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", origin.addr)])
        .expect("upstream");
    let (dependencies, _, _) = dependencies(Arc::new(upstream), &Capture::default());
    let server = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .expect("relay");
    let mut client = Connection::open(server.port()).await;
    let full = b"#EXTM3U\n#EXTINF:2,\nseg.ts?q=fixture\n#EXT-X-ENDLIST\n";
    let expected = &full[..16];
    for directory in ["hls", "redirect"] {
        let target = format!(
            "http://us1.vrcresolver.com:{}/api/proxy/{directory}/index.m3u8",
            origin.addr.port()
        );
        let path = play("partial", "index.m3u8", &target);
        client.send("GET", &path, &[("Range", "bytes=0-15")]).await;
        let reply = client.reply(false).await;
        assert_eq!((reply.status, reply.complete), (206, true));
        assert_eq!(
            reply.header("content-range"),
            Some(format!("bytes 0-15/{}", full.len()).as_str())
        );
        assert_eq!(reply.body, expected);
        assert_eq!(reply.header("etag"), Some("\"fixture\""));
        assert_eq!(reply.header("accept-ranges"), Some("bytes"));
        assert_eq!(
            reply.header("content-length"),
            Some(expected.len().to_string().as_str())
        );
    }
    server.stop().await;
    assert_eq!(origin.heads.lock().expect("partial requests").len(), 3);
}
