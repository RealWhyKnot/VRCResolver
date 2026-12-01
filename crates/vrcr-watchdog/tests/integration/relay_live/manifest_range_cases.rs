use super::manifest_bindings_cases::with_contract_master;
use super::*;

#[tokio::test]
async fn playback_contract_redirected_child_outside_proxy_uses_final_origin() {
    let origin = stub_origin().await;
    let hosts = [("us1.vrcresolver.com", origin.addr)];
    let upstream = ReqwestUpstream::with_overrides(tls(), &hosts).expect("upstream");
    let (dependencies, _, _) = dependencies(Arc::new(upstream), &Capture::default());
    let server = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .expect("relay");
    let base = format!("http://us1.vrcresolver.com:{}", origin.addr.port());
    let path = play(
        "outside",
        "index.m3u8",
        &format!("{base}/api/proxy/redirect/outside.m3u8"),
    );
    let mut player = Connection::open(server.port()).await;
    player
        .send(
            "GET",
            &path,
            &[
                ("Cookie", "fixture=private"),
                ("Authorization", "Bearer fixture"),
            ],
        )
        .await;
    let manifest = player.reply(false).await;
    let child = playlist_child(&manifest.body);
    let gateway =
        Url::parse(&format!("http://localhost:{}{path}", server.port())).expect("gateway");
    let child = gateway.join(child).expect("player resolves playlist URI");
    let segment = reqwest::Client::builder()
        .tls_backend_preconfigured(tls())
        .no_proxy()
        .resolve(hosts[0].0, hosts[0].1)
        .build()
        .expect("player HTTP client")
        .get(child.clone())
        .send()
        .await
        .expect("direct child response");
    assert_eq!(segment.status(), 200);
    assert_eq!(segment.bytes().await.expect("complete child"), "segment");
    assert_eq!(child.as_str(), format!("{base}/cdn/live/segment.ts"));
    let refused = player
        .get(&play(
            "outside",
            "segment.ts",
            &format!("{base}/cdn/live/segment.ts"),
        ))
        .await;
    assert_eq!(refused.status, 403);
    server.stop().await;
    let heads = origin.heads.lock().expect("origin requests");
    assert_eq!(heads.len(), 3);
    assert!(heads[1].starts_with("GET /cdn/live/index.m3u8 "));
    assert!(heads[2].starts_with("GET /cdn/live/segment.ts "));
    for head in heads.iter() {
        let head = head.to_ascii_lowercase();
        assert!(!head.contains("\r\ncookie:"));
        assert!(!head.contains("\r\nauthorization:"));
    }
}

#[tokio::test]
async fn playback_contract_unchanged_media_keeps_origin_revalidation() {
    let origin = stub_origin().await;
    let upstream = ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", origin.addr)])
        .expect("upstream");
    let (dependencies, _, _) = dependencies(Arc::new(upstream), &Capture::default());
    let server = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .expect("relay");
    let target = format!(
        "http://us1.vrcresolver.com:{}/api/proxy/video.mp4?q=collision-fixture",
        origin.addr.port()
    );
    let path = play("media-validator", "video.mp4", &target);
    let mut player = Connection::open(server.port()).await;
    let original = player.get(&path).await;
    let validator = original.header("etag").expect("origin validator");
    assert_eq!(
        (original.status, original.complete, original.body.len()),
        (200, true, 5000)
    );
    player
        .send("GET", &path, &[("If-None-Match", validator)])
        .await;
    let fresh = player.reply(false).await;
    assert_eq!(
        (fresh.status, fresh.complete, fresh.header("etag")),
        (304, true, Some(validator))
    );
    assert_eq!(fresh.body, Vec::<u8>::new());
    server.stop().await;
}

#[tokio::test]
async fn playback_contract_raw_ranges_cannot_validate_transformed_full_playlist() {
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
    let path = play("conditional", "index.m3u8", &target);
    let mut player = Connection::open(server.port()).await;
    let full = b"#EXTM3U\n#EXTINF:2,\nseg.ts?q=fixture\n#EXT-X-ENDLIST\n";
    let mut stored = Vec::new();
    for (range, start, end) in [("bytes=0-15", 0, 15), ("bytes=16-", 16, full.len() - 1)] {
        player.send("GET", &path, &[("Range", range)]).await;
        let reply = player.reply(false).await;
        assert_eq!((reply.status, reply.complete), (206, true));
        assert_eq!(
            reply.header("content-range"),
            Some(format!("bytes {start}-{end}/{}", full.len()).as_str())
        );
        assert_eq!(reply.header("etag"), Some("\"fixture\""));
        assert_eq!(reply.body, full[start..=end]);
        stored.extend(reply.body);
    }
    assert_eq!(stored, full);
    player
        .send(
            "GET",
            &path,
            &[("Range", "bytes=16-"), ("If-None-Match", "\"fixture\"")],
        )
        .await;
    let raw = player.reply(false).await;
    assert_eq!(
        (raw.status, raw.complete, raw.header("etag")),
        (304, true, Some("\"fixture\""))
    );
    assert_eq!(raw.body, Vec::<u8>::new());
    player
        .send("GET", &path, &[("If-None-Match", "\"fixture\"")])
        .await;
    let revalidated = player.reply(false).await;
    let selected = if revalidated.status == 304 {
        &stored
    } else {
        &revalidated.body
    };
    let child = player
        .get(&local_child(&path, playlist_child(selected)))
        .await;
    let unconditional = player.get(&path).await;
    assert_eq!((unconditional.status, unconditional.complete), (200, true));
    let control = player
        .get(&local_child(&path, playlist_child(&unconditional.body)))
        .await;
    assert_eq!(
        (control.status, control.complete, control.body.as_slice()),
        (200, true, b"media".as_slice())
    );
    assert_eq!(
        (
            revalidated.status,
            revalidated.complete,
            child.status,
            child.complete,
            child.body.as_slice()
        ),
        (200, true, 200, true, b"media".as_slice())
    );
    assert_eq!(revalidated.header("etag"), None);
    assert_eq!(revalidated.body, unconditional.body);
    assert_ne!(revalidated.body, stored);
    player
        .send(
            "GET",
            &path,
            &[("Range", "bytes=0-"), ("If-None-Match", "\"fixture\"")],
        )
        .await;
    let complete_range = player.reply(false).await;
    assert_eq!(
        (
            complete_range.status,
            complete_range.complete,
            complete_range.header("etag")
        ),
        (200, true, None)
    );
    assert_eq!(complete_range.body, unconditional.body);
    server.stop().await;
}

fn playlist_child(manifest: &[u8]) -> &str {
    std::str::from_utf8(manifest)
        .expect("playlist text")
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .expect("playlist URI")
}

async fn follow_ranged_playlist(client: &mut Connection, path: &str, playlist: Reply) {
    let manifest = std::str::from_utf8(&playlist.body).expect("ranged playlist");
    let segments = manifest
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    assert_eq!(segments.clone().count(), 3);
    for (child, expected) in segments.zip([
        b"root segment".as_slice(),
        b"absolute segment".as_slice(),
        b"nested segment".as_slice(),
    ]) {
        let reply = client.get(&local_child(path, child)).await;
        assert_eq!(
            (reply.status, reply.complete, reply.body.as_slice()),
            (200, true, expected)
        );
    }
    assert_eq!((playlist.status, playlist.complete), (200, true));
    assert_eq!(playlist.header("content-range"), None);
    assert_eq!(playlist.header("accept-ranges"), None);
    assert_eq!(playlist.header("etag"), None);
    assert_eq!(playlist.header("content-length"), None);
    assert_eq!(playlist.header("transfer-encoding"), Some("chunked"));
}

#[tokio::test]
async fn playback_contract_complete_ranged_playlist_locates_every_child() {
    let requests = with_contract_master(async |client, children_paths| {
        let path = &children_paths[3];
        client.send("GET", path, &[("Range", "bytes=0-")]).await;
        let playlist = client.reply(false).await;
        follow_ranged_playlist(client, path, playlist).await;
        let regular = client.get(path).await;
        follow_ranged_playlist(client, path, regular).await;
    })
    .await;
    assert_eq!(requests.len(), 9);
    assert!(
        requests[1]
            .to_ascii_lowercase()
            .contains("\r\nrange: bytes=0-\r\n")
    );
    for range in [&requests[2..5], &requests[6..9]] {
        assert_eq!(
            range
                .iter()
                .map(|head| head.lines().next().expect("request line"))
                .collect::<Vec<_>>(),
            [
                "GET /api/proxy/review/root%20fixture%2f.ts?tag=%2b HTTP/1.1",
                "GET /api/proxy/review/absolute.ts HTTP/1.1",
                "GET /api/proxy/review/nested/seg.ts HTTP/1.1",
            ]
        );
    }
}

#[tokio::test]
async fn redirected_range_uses_the_effective_directory_and_drops_private_headers() {
    let requests = with_contract_master(async |client, children_paths| {
        let path = &children_paths[4];
        let headers = [("Range", "bytes=0-"), ("X-Fixture-Private", "fixture")];
        client.send("GET", path, &headers).await;
        let playlist = client.reply(false).await;
        follow_ranged_playlist(client, path, playlist).await;
    })
    .await;
    assert_eq!(requests.len(), 6);
    assert!(requests[1].starts_with("GET /api/proxy/review/ranged-redirect.m3u8 HTTP/1.1\r\n"));
    {
        let request = &requests[2];
        assert!(request.starts_with("GET /api/proxy/review/nested/variant.m3u8 HTTP/1.1\r\n"));
        let request = request.to_ascii_lowercase();
        assert!(request.contains("\r\nrange: bytes=0-\r\n"));
        assert!(!request.contains("\r\nx-fixture-private:"));
        assert!(request.contains("\r\nhost: us2.vrcresolver.com:"));
    }
    assert!(requests[5].starts_with("GET /api/proxy/review/nested/seg.ts HTTP/1.1\r\n"));
    assert!(
        requests[5]
            .to_ascii_lowercase()
            .contains("\r\nhost: us2.vrcresolver.com:")
    );
}
