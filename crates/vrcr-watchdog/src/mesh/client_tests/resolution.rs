use super::*;

#[tokio::test]
async fn rate_limited_resolve_with_id_fails_that_pending_only() {
    let harness = Harness::new();
    let mut limited = harness.pending("req1");
    let mut other = harness.pending("req2");

    harness.json(r#"{"action":"rate_limited","meshAction":"resolve","limit":10,"windowSeconds":60,"retryAfterSeconds":6,"id":"req1"}"#)
        .await;

    let result = done(&mut limited).unwrap_or_else(|| panic!("req1 still pending"));
    assert_eq!(result.reason.as_deref(), Some(fallback::RATE_LIMITED));
    assert_eq!(result.action, action::FALLBACK_NATIVE);
    assert!(done(&mut other).is_none());
    assert!(
        harness
            .cooldown()
            .is_some_and(|instant| instant > Instant::now())
    );
}

#[tokio::test]
async fn rate_limited_resolve_without_id_fails_all_pending() {
    let harness = Harness::new();
    let mut first = harness.pending("a");
    let mut second = harness.pending("b");

    harness.json(r#"{"action":"rate_limited","meshAction":"resolve","limit":10,"windowSeconds":60,"retryAfterSeconds":6}"#)
        .await;

    let mesh_result = done(&mut first).unwrap_or_else(|| panic!("a still pending"));
    assert!(done(&mut second).is_some());
    assert_eq!(mesh_result.reason.as_deref(), Some(fallback::RATE_LIMITED));
    assert!(
        harness
            .log()
            .contains("failing 2 pending requests reason=rate_limited ids=a,b")
    );
}

#[tokio::test]
async fn resolve_short_circuits_during_the_cooldown_without_wire_traffic() {
    let harness = Harness::new();
    *super::super::lock(&harness.client.inner.rate_limited_until) =
        Some(Instant::now() + Duration::from_secs(30));
    let request = ResolveRequest {
        url: "https://example.com/v".to_owned(),
        ..ResolveRequest::default()
    };

    let result = harness
        .client
        .resolve(&request, Instant::now() + Duration::from_secs(5))
        .await
        .unwrap_or_else(|error| panic!("{error}"));

    assert_eq!(result.action, action::FALLBACK_NATIVE);
    assert_eq!(result.reason.as_deref(), Some(fallback::RATE_LIMITED));
    let frame: ResolveResponse =
        serde_json::from_slice(&result.frame).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(frame.reason.as_deref(), Some(fallback::RATE_LIMITED));
    assert_eq!(frame.id.len(), 32);
    assert!(super::super::lock(&harness.client.inner.pending).is_empty());
}

#[tokio::test]
async fn resolved_url_remembers_the_correlation_id_for_later_feedback() {
    let harness = Harness::new();
    let _receiver = harness.pending("r1");
    super::super::lock(&harness.client.inner.inflight_correlation_ids)
        .insert("r1".to_owned(), "cid-1".to_owned());

    harness
        .json(r#"{"action":"resolved","id":"r1","url":"https://media.example/v.mp4"}"#)
        .await;

    assert_eq!(
        harness
            .client
            .inner
            .lookup_recent_correlation_id("https://media.example/v.mp4")
            .as_deref(),
        Some("cid-1")
    );
    assert!(super::super::lock(&harness.client.inner.inflight_correlation_ids).is_empty());
}

#[tokio::test]
async fn recent_correlation_ids_are_capped_and_expire() {
    let harness = Harness::new();
    let inner = &harness.client.inner;
    for index in 0..=super::super::MAX_RECENT_CORRELATION_IDS {
        inner.remember_resolved_url_correlation_id(
            &format!("https://m.example/{index}"),
            &format!("c{index}"),
        );
    }

    assert_eq!(
        super::super::lock(&inner.recent_correlation_ids).len(),
        super::super::MAX_RECENT_CORRELATION_IDS
    );
    assert!(
        inner
            .lookup_recent_correlation_id("https://m.example/0")
            .is_none()
    );
    assert_eq!(
        inner
            .lookup_recent_correlation_id(&format!(
                "https://m.example/{}",
                super::super::MAX_RECENT_CORRELATION_IDS
            ))
            .as_deref(),
        Some(format!("c{}", super::super::MAX_RECENT_CORRELATION_IDS).as_str())
    );

    if let Some(old) =
        Instant::now().checked_sub(RECENT_CORRELATION_IDS_TTL + Duration::from_secs(1))
    {
        super::super::lock(&inner.recent_correlation_ids).insert(
            "https://m.example/old".to_owned(),
            ("c-old".to_owned(), old),
        );
        assert!(
            inner
                .lookup_recent_correlation_id("https://m.example/old")
                .is_none()
        );
    }
}

#[tokio::test]
async fn failing_many_pending_requests_lists_only_the_first_eight_ids() {
    let harness = Harness::new();
    let mut receivers = Vec::new();
    for index in 0..10 {
        receivers.push(harness.pending(&format!("id{index:02}")));
    }

    harness
        .client
        .inner
        .fail_all_pending(fallback::SERVER_UNREACHABLE);

    assert!(
        receivers
            .iter_mut()
            .all(|receiver| done(receiver).is_some())
    );
    assert!(harness.log().contains(
        "failing 10 pending requests reason=server_unreachable ids=id00,id01,id02,id03,id04,id05,id06,id07,...(+2)"
    ));
}

#[tokio::test]
async fn resolve_log_goes_to_the_file_only() {
    let harness = Harness::new();

    harness
        .json(r#"{"action":"resolve_log","id":"r1","level":"warn","message":"trying tv"}"#)
        .await;

    assert_eq!(harness.output.text(), "");
    assert!(
        harness
            .log()
            .contains("[mesh][resolve_log] id=r1 level=warn phase=trying config=tv")
    );
}

#[tokio::test]
async fn resolve_during_a_long_outage_fails_fast() {
    let harness = Harness::new();
    let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(120)) else {
        return;
    };
    *super::super::lock(&harness.client.inner.link_down_since) = long_ago;
    let request = ResolveRequest {
        id: "r1".to_owned(),
        url: "https://www.youtube.com/watch?v=abc".to_owned(),
        ..ResolveRequest::default()
    };

    let started = std::time::Instant::now();
    let result = harness
        .client
        .resolve(&request, Instant::now() + Duration::from_secs(20))
        .await
        .unwrap_or_else(|error| panic!("{error}"));

    assert_eq!(result.reason.as_deref(), Some(fallback::SERVER_UNREACHABLE));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
    assert!(super::super::lock(&harness.client.inner.pending).is_empty());
    assert!(super::super::lock(&harness.client.inner.inflight_correlation_ids).is_empty());
}

#[tokio::test]
async fn feedback_without_a_link_is_dropped() {
    let harness = Harness::new();
    harness.client.send_playback_feedback(crate::ipc::Feedback {
        url: "https://example.com/v".to_owned(),
        kind: vrcr_shared::wire::feedback::PLAYING,
        ms_since_open: 10,
        delivered_height: None,
        detail: None,
        correlation_id: None,
        source_url: None,
        signals: None,
    });
    assert!(!harness.client.is_connected());
    drop(harness.dir);
}

#[tokio::test]
async fn rate_limited_cooldown_is_clamped_to_the_ceiling() {
    let harness = Harness::new();

    harness.json(r#"{"action":"rate_limited","meshAction":"resolve","limit":10,"windowSeconds":60,"retryAfterSeconds":86400}"#)
        .await;

    let until = harness.cooldown().unwrap_or_else(|| panic!("no cooldown"));
    assert!(until <= Instant::now() + Duration::from_secs(61));
    assert!(until > Instant::now());
}
