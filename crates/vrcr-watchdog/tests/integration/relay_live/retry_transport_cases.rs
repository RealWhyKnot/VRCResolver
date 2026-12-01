use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playback_transport_failures_print_once_until_recovery() {
    struct Transport {
        kind: &'static str,
        healthy: std::sync::atomic::AtomicBool,
    }
    impl Upstream for Transport {
        fn send(&self, _: UpstreamRequest) -> Sending<'_> {
            Box::pin(async move {
                if self.healthy.load(Ordering::SeqCst) {
                    return Ok(UpstreamResponse {
                        direct: true,
                        final_url: None,
                        status: StatusCode::OK,
                        headers: HeaderMap::new(),
                        body: Box::pin(futures_util::stream::empty()),
                    });
                }
                if self.kind == "deadline" {
                    return std::future::pending().await;
                }
                Err(UpstreamError::new(self.kind, "private transport details"))
            })
        }
    }
    for (kind, sentence, status) in [
        ("connect_error", "Couldn't reach the server.", 502),
        ("request_error", "A request to the server failed.", 502),
        ("timeout", "The server took too long to answer.", 502),
        ("deadline", "The server took too long to answer.", 504),
    ] {
        let upstream = Arc::new(Transport {
            kind,
            healthy: std::sync::atomic::AtomicBool::new(false),
        });
        let output = Capture::default();
        let (dependencies, _, _) = dependencies(Arc::<Transport>::clone(&upstream), &output);
        let mut config = RelayConfig::http(0);
        config.timeout = Some(Duration::from_millis(30));
        let server = RelayServer::start(config, dependencies)
            .await
            .expect("relay");
        let mut client = Connection::open(server.port()).await;
        let path = play("transport", "seg.ts", &upstream_url("transport", "seg.ts"));
        for _ in 0..3 {
            assert_eq!(client.get(&path).await.status, status);
        }
        assert_eq!(output.text().matches(sentence).count(), 1, "{kind}");
        upstream.healthy.store(true, Ordering::SeqCst);
        assert_eq!(client.get(&path).await.status, 200);
        assert!(eventually(|| server.in_flight() == 0, WITHIN).await);
        upstream.healthy.store(false, Ordering::SeqCst);
        assert_eq!(client.get(&path).await.status, status);
        assert_eq!(output.text().matches(sentence).count(), 2, "{kind}");
        assert!(!output.text().contains("private transport details"));
        assert!(!output.text().contains("[hitch]"));
        server.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_success_clears_a_failure_installed_by_an_overlapping_request() {
    overlapping_retry(1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_failure_cannot_suppress_requests_after_a_newer_success() {
    overlapping_retry(0).await;
}

async fn overlapping_retry(failing_request: usize) {
    struct Racing {
        hits: AtomicUsize,
        release: tokio::sync::Notify,
        failing_request: usize,
    }
    impl Upstream for Racing {
        fn send(&self, _: UpstreamRequest) -> Sending<'_> {
            let index = self.hits.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if index == 0 {
                    self.release.notified().await;
                }
                let mut headers = HeaderMap::new();
                headers.insert("content-length", HeaderValue::from_static("2"));
                headers.insert("retry-after", HeaderValue::from_static("30"));
                Ok(UpstreamResponse {
                    direct: true,
                    final_url: None,
                    status: if index == self.failing_request {
                        StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        StatusCode::OK
                    },
                    headers,
                    body: Box::pin(futures_util::stream::once(async {
                        Ok(Bytes::from_static(b"ok"))
                    })),
                })
            })
        }
    }
    let upstream = Arc::new(Racing {
        hits: AtomicUsize::new(0),
        release: tokio::sync::Notify::new(),
        failing_request,
    });
    let output = Capture::default();
    let (dependencies, _, _) = dependencies(Arc::<Racing>::clone(&upstream), &output);
    let server = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .expect("relay");
    let path = play("overlap", "seg.ts", &upstream_url("dead", "seg.ts"));
    let first_path = path.clone();
    let port = server.port();
    let first = tokio::spawn(async move { Connection::open(port).await.get(&first_path).await });
    assert!(eventually(|| upstream.hits.load(Ordering::SeqCst) == 1, WITHIN).await);
    let mut other = Connection::open(port).await;
    assert_eq!(
        other.get(&path).await.status,
        if failing_request == 1 { 503 } else { 200 }
    );
    if failing_request == 1 {
        assert_eq!(other.get(&path).await.status, 503);
    }
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 2);
    upstream.release.notify_one();
    assert_eq!(
        first.await.expect("first").status,
        if failing_request == 0 { 503 } else { 200 }
    );
    assert_eq!(other.get(&path).await.status, 200);
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 3);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_real_transport_marks_redirected_responses_untrusted() {
    let stub = stub_origin().await;
    let upstream = ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", stub.addr)])
        .expect("upstream");
    for (path, direct) in [("full/video.mp4", true), ("hop/x.ts", false)] {
        let response = upstream
            .send(UpstreamRequest {
                method: Method::GET,
                url: Url::parse(&format!(
                    "http://us1.vrcresolver.com:{}/api/proxy/{path}",
                    stub.addr.port()
                ))
                .expect("URL"),
                headers: HeaderMap::new(),
            })
            .await
            .expect("response");
        assert_eq!(response.status, StatusCode::OK);
        assert_eq!(response.direct, direct);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_manifest_failure_cannot_retire_or_fail_a_recovered_route() {
    for recreate in [false, true] {
        struct Racing {
            hits: AtomicUsize,
            release: tokio::sync::Notify,
            recreate: bool,
        }
        impl Upstream for Racing {
            fn send(&self, _: UpstreamRequest) -> Sending<'_> {
                let index = self.hits.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if index == 0 {
                        self.release.notified().await;
                    }
                    let body = if index == 0 { "unavailable" } else { MANIFEST };
                    let mut headers = HeaderMap::new();
                    headers.insert("content-length", HeaderValue::from(body.len()));
                    headers.insert(
                        "content-type",
                        HeaderValue::from_static("application/vnd.apple.mpegurl"),
                    );
                    if index == 0 && self.recreate {
                        headers.insert(
                            "x-vrcr-reason",
                            HeaderValue::from_static("stream_recreate_required"),
                        );
                    }
                    Ok(UpstreamResponse {
                        direct: true,
                        final_url: None,
                        status: if index == 0 {
                            StatusCode::SERVICE_UNAVAILABLE
                        } else {
                            StatusCode::OK
                        },
                        headers,
                        body: Box::pin(futures_util::stream::once(async move {
                            Ok(Bytes::from_static(body.as_bytes()))
                        })),
                    })
                })
            }
        }
        let upstream = Arc::new(Racing {
            hits: AtomicUsize::new(0),
            release: tokio::sync::Notify::new(),
            recreate,
        });
        let output = Capture::default();
        let (mut dependencies, stats, _) = dependencies(Arc::<Racing>::clone(&upstream), &output);
        let failures = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&failures);
        dependencies.recovery.failed = Some(Arc::new(move |failure| {
            recorded.lock().expect("failures").push(failure.clone())
        }));
        let invalidations = Arc::new(Mutex::new(Vec::new()));
        let removed = Arc::clone(&invalidations);
        dependencies.recovery.invalidate = Some(Arc::new(move |url| {
            removed.lock().expect("invalidations").push(url.to_owned())
        }));
        let target = upstream_url("recovered", "index.m3u8");
        let request = vrcr_shared::wire::ResolveRequest {
            id: "recovered-route".to_owned(),
            url: "https://source.example/recovered".to_owned(),
            ..Default::default()
        };
        let now = (dependencies.now)();
        stats
            .playback
            .resolving(&request, now, &dependencies.console);
        stats.playback.resolved(
            &request,
            &vrcr_shared::wire::ResolveResponse {
                id: request.id.clone(),
                action: "resolved".to_owned(),
                url: Some(target.clone()),
                ..Default::default()
            },
            vrcr_watchdog::diagnostics::ResolveDelivery {
                cached: false,
                retried: false,
                bytes: 100,
            },
            now,
            &dependencies.console,
        );
        stats
            .playback
            .resolver_origin(&request.id, "us1.vrcresolver.com");
        let server = RelayServer::start(RelayConfig::http(0), dependencies)
            .await
            .expect("relay");
        let path = play("recovered", "index.m3u8", &target);
        let first_path = path.clone();
        let port = server.port();
        let first =
            tokio::spawn(async move { Connection::open(port).await.get(&first_path).await });
        assert!(eventually(|| upstream.hits.load(Ordering::SeqCst) == 1, WITHIN).await);
        let mut newer = Connection::open(port).await;
        let success = newer.get(&path).await;
        assert_eq!(success.status, 200);
        assert!(success.complete);
        upstream.release.notify_one();
        assert_eq!(first.await.expect("older request").status, 503);
        assert!(eventually(|| server.in_flight() == 0, WITHIN).await);
        assert!(
            failures.lock().expect("failures").is_empty(),
            "recreate={recreate}"
        );
        assert!(invalidations.lock().expect("invalidations").is_empty());
        assert_eq!(newer.get(&path).await.status, 200);
        assert_eq!(upstream.hits.load(Ordering::SeqCst), 3);
        server.stop().await;
    }
}
