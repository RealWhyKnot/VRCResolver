use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalls_and_failures_hit_the_timeouts() {
    let harness = harness(Some(Duration::from_millis(500))).await;
    let port = harness.server.port();

    let mut connection = Connection::open(port).await;
    let reply = connection
        .get(&play(
            "sh",
            "seg.ts",
            &upstream_url("stall-headers", "seg.ts"),
        ))
        .await;
    assert_eq!(reply.status, 504);

    let mut connection = Connection::open(port).await;
    let reply = connection
        .get(&play("sb", "seg.ts", &upstream_url("stall-body", "seg.ts")))
        .await;
    assert_eq!(reply.status, 200);
    assert!(!reply.complete);

    let mut connection = Connection::open(port).await;
    let reply = connection
        .get(&play(
            "ms",
            "index.m3u8",
            &upstream_url("manifest-stall", "index.m3u8"),
        ))
        .await;
    assert_eq!(reply.status, 200);
    assert!(!reply.complete);

    let mut connection = Connection::open(port).await;
    let reply = connection
        .get(&play("f", "seg.ts", &upstream_url("fail", "seg.ts")))
        .await;
    assert_eq!(reply.status, 502);
    for code in [404u16, 500] {
        let mode = format!("status-{code}");
        let reply = connection
            .get(&play("s", "seg.ts", &upstream_url(&mode, "seg.ts")))
            .await;
        assert_eq!(
            (reply.status, reply.body.as_slice(), reply.complete),
            (code, &b"nope"[..], true)
        );
    }

    assert!(
        eventually(
            || harness.script.open() == 0 && harness.server.in_flight() == 0,
            WITHIN
        )
        .await
    );
    let text = harness.output.logs();
    assert!(text.contains("reason=upstream_timeout"), "{text}");
    assert!(text.contains("reason=body_idle_timeout"), "{text}");
    assert!(
        text.matches("reason=upstream_timeout").count() >= 2,
        "{text}"
    );
    assert!(text.contains("reason=connect_error"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_client_is_aborted_while_the_next_request_is_served() {
    let harness = harness(Some(Duration::from_millis(500))).await;
    let port = harness.server.port();
    let mut stalled = Connection::open(port).await;
    stalled
        .send(
            "GET",
            &play("st", "seg.ts", &upstream_url("endless", "seg.ts")),
            &[],
        )
        .await;
    assert!(eventually(|| harness.script.open() == 1, WITHIN).await);

    let mut next = Connection::open(port).await;
    let reply = next
        .get(&play("nx", "seg.ts", &upstream_url("full-1000", "seg.ts")))
        .await;
    assert_eq!(
        (reply.status, reply.body.len(), reply.complete),
        (200, 1000, true)
    );

    assert!(eventually(|| harness.script.open() == 0, Duration::from_secs(10)).await);
    assert!(
        harness.output.logs().contains("reason=body_write_timeout"),
        "{}",
        harness.output.logs()
    );
    let reply = tokio::time::timeout(Duration::from_secs(10), stalled.read_reply(false))
        .await
        .unwrap_or_else(|_| panic!("stalled client never saw the reset"));
    assert!(!reply.complete);
    assert!(eventually(|| harness.server.in_flight() == 0, WITHIN).await);
}
