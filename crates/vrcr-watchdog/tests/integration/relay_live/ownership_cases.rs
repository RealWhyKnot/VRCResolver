use super::*;
use futures_util::StreamExt;

struct Racing {
    hits: AtomicUsize,
    release: tokio::sync::Notify,
    recreate: bool,
    observation: Observation,
}

const PLAYLIST: &[u8] = b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-ENDLIST";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Observation {
    Cancelled,
    Head,
    Range,
    Manifest,
}

impl Upstream for Racing {
    fn send(&self, _: UpstreamRequest) -> Sending<'_> {
        let index = self.hits.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if index == 0 {
                self.release.notified().await;
            }
            let status = match index {
                0 if self.recreate => 503,
                1 if self.observation == Observation::Range => 206,
                2 if !self.recreate => 403,
                _ => 200,
            };
            let mut headers = HeaderMap::new();
            let is_manifest = index == 1 && self.observation == Observation::Manifest;
            let bytes = if is_manifest { PLAYLIST } else { b"abc" };
            headers.insert("content-length", HeaderValue::from(bytes.len()));
            if is_manifest {
                headers.insert(
                    "content-type",
                    HeaderValue::from_static("application/vnd.apple.mpegurl"),
                );
            } else if index == 1 {
                headers.insert("content-type", HeaderValue::from_static("video/mp4"));
            }
            if index == 0 && self.recreate {
                headers.insert(
                    "x-vrcr-reason",
                    HeaderValue::from_static("stream_recreate_required"),
                );
            }
            if status == 206 {
                headers.insert("content-range", HeaderValue::from_static("bytes 10-12/30"));
            }
            let body: vrcr_watchdog::relay::upstream::BodyStream =
                if index == 1 && self.observation == Observation::Cancelled {
                    Box::pin(
                        futures_util::stream::once(async { Ok(Bytes::from_static(b"x")) })
                            .chain(futures_util::stream::pending()),
                    )
                } else {
                    Box::pin(futures_util::stream::once(async move {
                        Ok(Bytes::from_static(bytes))
                    }))
                };
            Ok(UpstreamResponse {
                direct: true,
                final_url: None,
                status: StatusCode::from_u16(status).expect("status"),
                headers,
                body,
            })
        })
    }
}

enum Scenario {
    CancelledRecreation,
    CancelledMedia,
    CompletedRange,
    CompletedExtensionlessRange,
    CompletedExtensionlessManifest,
    CancelledExtensionless,
    ExtensionlessHead,
}

async fn overlap(scenario: Scenario) {
    let observation = match scenario {
        Scenario::CancelledRecreation
        | Scenario::CancelledMedia
        | Scenario::CancelledExtensionless => Observation::Cancelled,
        Scenario::CompletedRange | Scenario::CompletedExtensionlessRange => Observation::Range,
        Scenario::CompletedExtensionlessManifest => Observation::Manifest,
        Scenario::ExtensionlessHead => Observation::Head,
    };
    let recreate = !matches!(scenario, Scenario::CancelledMedia);
    let upstream = Arc::new(Racing {
        hits: AtomicUsize::new(0),
        release: tokio::sync::Notify::new(),
        recreate,
        observation,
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
    let target = upstream_url("ownership", "video.mp4");
    let request = vrcr_shared::wire::ResolveRequest {
        id: "ownership-resolve".to_owned(),
        url: "https://source.example/ownership".to_owned(),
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
    let path = play("ownership", "video.mp4", &target);
    let first_path = path.clone();
    let port = server.port();
    let older = tokio::spawn(async move { Connection::open(port).await.get(&first_path).await });
    assert!(eventually(|| upstream.hits.load(Ordering::SeqCst) == 1, WITHIN).await);
    let newer_path = if matches!(
        scenario,
        Scenario::CompletedExtensionlessRange
            | Scenario::CompletedExtensionlessManifest
            | Scenario::CancelledExtensionless
            | Scenario::ExtensionlessHead
    ) {
        play("ownership", "stream", &upstream_url("ownership", "stream"))
    } else {
        path.clone()
    };
    let mut newer = Connection::open(port).await;
    match observation {
        Observation::Cancelled => {
            newer.send("GET", &newer_path, &[]).await;
            assert!(
                newer
                    .line()
                    .await
                    .expect("headers")
                    .starts_with("HTTP/1.1 200")
            );
            while !newer.line().await.expect("header line").is_empty() {}
            assert!(newer.need(1).await);
        }
        Observation::Range => {
            newer
                .send("GET", &newer_path, &[("Range", "bytes=10-12")])
                .await;
            let reply = newer.reply(false).await;
            assert_eq!(reply.status, 206);
            assert_eq!(reply.header("content-range"), Some("bytes 10-12/30"));
            assert_eq!(reply.header("content-type"), Some("video/mp4"));
            assert_eq!(reply.body, b"abc");
            assert!(reply.complete);
        }
        Observation::Head => {
            newer.send("HEAD", &newer_path, &[]).await;
            let reply = newer.reply(true).await;
            assert_eq!(
                (reply.status, reply.complete, reply.body.is_empty()),
                (200, true, true)
            );
            assert_eq!(reply.header("content-length"), Some("3"));
        }
        Observation::Manifest => {
            let reply = newer.get(&newer_path).await;
            assert_eq!(
                (reply.status, reply.complete, reply.body.as_slice()),
                (200, true, PLAYLIST)
            );
        }
    }
    drop(newer);
    assert!(eventually(|| server.in_flight() == 1, WITHIN).await);
    upstream.release.notify_one();
    let older = older.await.expect("older request");
    let retires = recreate && matches!(observation, Observation::Cancelled | Observation::Head);
    assert_eq!(
        older.status,
        if retires {
            410
        } else if recreate {
            503
        } else {
            200
        }
    );
    assert!(older.complete);
    assert!(eventually(|| server.in_flight() == 0, WITHIN).await);
    let next = Connection::open(port).await.get(&path).await;
    assert_eq!(
        next.status,
        if retires {
            410
        } else if recreate {
            200
        } else {
            403
        }
    );
    assert!(eventually(|| server.in_flight() == 0, WITHIN).await);
    assert_eq!(
        upstream.hits.load(Ordering::SeqCst),
        if retires { 2 } else { 3 }
    );
    assert_eq!(
        invalidations.lock().expect("invalidations").len(),
        if retires { 2 } else { 0 }
    );
    let failures = failures.lock().expect("failures").clone();
    if retires {
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].reason, "http_410");
    } else {
        assert!(failures.is_empty(), "{failures:?}");
    }
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_response_cannot_suppress_required_recreation() {
    overlap(Scenario::CancelledRecreation).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_response_cannot_hide_an_older_complete_media_get() {
    overlap(Scenario::CancelledMedia).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_completed_range_prevents_older_response_retirement_of_the_play() {
    overlap(Scenario::CompletedRange).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playback_contract_extensionless_range_fences_older_failure() {
    overlap(Scenario::CompletedExtensionlessRange).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completed_extensionless_manifest_fences_older_failure() {
    overlap(Scenario::CompletedExtensionlessManifest).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_extensionless_media_cannot_fence_older_failure() {
    overlap(Scenario::CancelledExtensionless).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extensionless_media_head_cannot_fence_older_failure() {
    overlap(Scenario::ExtensionlessHead).await;
}
