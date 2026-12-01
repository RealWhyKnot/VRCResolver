use super::*;

async fn validator_origin(include_type: bool) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("origin");
    let addr = listener.local_addr().expect("origin address");
    let hits = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let observed = Arc::clone(&observed);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buffer = [0; 4096];
                while !head.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let read = socket.read(&mut buffer).await.expect("request");
                    if read == 0 {
                        return;
                    }
                    head.extend_from_slice(&buffer[..read]);
                }
                let count = observed.fetch_add(1, Ordering::SeqCst);
                let conditional = String::from_utf8_lossy(&head)
                    .to_ascii_lowercase()
                    .contains("\r\nif-none-match: \"fixture\"\r\n");
                let response = if conditional {
                    format!(
                        "HTTP/1.1 304 Not Modified\r\nETag: \"fixture\"\r\n{}Connection: close\r\n\r\n",
                        if include_type {
                            "Content-Type: video/mp4\r\n"
                        } else {
                            ""
                        }
                    )
                } else if count == 0 {
                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 5\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\nmedia".to_owned()
                } else {
                    let _ = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut buffer))
                        .await;
                    return;
                };
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    (addr, hits)
}

#[tokio::test]
async fn completed_media_revalidation_without_content_type_keeps_304() {
    for include_type in [true, false] {
        for file in ["video.mp4", "resource"] {
            let (addr, hits) = validator_origin(include_type).await;
            let upstream = ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", addr)])
                .expect("upstream");
            let (dependencies, _, _) = dependencies(Arc::new(upstream), &Capture::default());
            let mut config = RelayConfig::http(0);
            config.timeout = Some(Duration::from_millis(250));
            let server = RelayServer::start(config, dependencies)
                .await
                .expect("relay");
            let path = play(
                "media-revalidate",
                file,
                &format!(
                    "http://us1.vrcresolver.com:{}/api/proxy/{file}",
                    addr.port()
                ),
            );
            let mut player = Connection::open(server.port()).await;
            let original = player.get(&path).await;
            assert_eq!(
                (original.status, original.complete, original.body.as_slice()),
                (200, true, b"media".as_slice())
            );
            player
                .send("GET", &path, &[("If-None-Match", "\"fixture\"")])
                .await;
            let response = player.reply(false).await;
            assert_eq!(
                (response.status, response.complete, response.body.len()),
                (304, true, 0),
                "type={include_type}, file={file}"
            );
            assert_eq!(response.header("etag"), Some("\"fixture\""));
            assert_eq!(hits.load(Ordering::SeqCst), 2);
            server.stop().await;
        }
    }
}

#[tokio::test]
async fn completed_play_suppresses_an_older_timeout_notice() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("origin");
    let addr = listener.local_addr().expect("origin address");
    let hits = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let observed = Arc::clone(&observed);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buffer = [0; 4096];
                while !head.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let read = socket.read(&mut buffer).await.expect("request");
                    if read == 0 {
                        return;
                    }
                    head.extend_from_slice(&buffer[..read]);
                }
                observed.fetch_add(1, Ordering::SeqCst);
                if String::from_utf8_lossy(&head).contains("pending.m3u8") {
                    let _ = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut buffer))
                        .await;
                } else {
                    let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: 5\r\nConnection: close\r\n\r\nmedia").await;
                }
            });
        }
    });
    let upstream =
        ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", addr)]).expect("upstream");
    let output = Capture::default();
    let (dependencies, _, _) = dependencies(Arc::new(upstream), &output);
    let mut config = RelayConfig::http(0);
    config.timeout = Some(Duration::from_millis(500));
    let server = RelayServer::start(config, dependencies)
        .await
        .expect("relay");
    let base = format!("http://us1.vrcresolver.com:{}/api/proxy", addr.port());
    let pending = play(
        "recovering",
        "pending.m3u8",
        &format!("{base}/pending.m3u8"),
    );
    let port = server.port();
    let failed = tokio::spawn(async move { Connection::open(port).await.get(&pending).await });
    assert!(eventually(|| hits.load(Ordering::SeqCst) == 1, WITHIN).await);
    let mut player = Connection::open(port).await;
    let media = player
        .get(&play("recovering", "seg.ts", &format!("{base}/seg.ts")))
        .await;
    assert_eq!(
        (media.status, media.complete, media.body.as_slice()),
        (200, true, b"media".as_slice())
    );
    assert!(eventually(|| server.in_flight() == 1, WITHIN).await);
    assert_eq!(failed.await.expect("older request").status, 504);
    let warning = "The server took too long to answer.";
    assert_eq!(output.text().matches(warning).count(), 0);
    assert_eq!(
        player
            .get(&play(
                "current",
                "pending.m3u8",
                &format!("{base}/pending.m3u8")
            ))
            .await
            .status,
        504
    );
    assert_eq!(output.text().matches(warning).count(), 1);
    server.stop().await;
}
