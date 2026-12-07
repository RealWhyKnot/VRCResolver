use super::*;

#[tokio::test]
async fn rate_limited_non_resolve_action_sets_no_cooldown() {
    let harness = Harness::new();

    harness.json(r#"{"action":"rate_limited","meshAction":"playback_feedback","limit":30,"windowSeconds":60,"retryAfterSeconds":2}"#)
        .await;

    assert!(harness.cooldown().is_none());
    assert!(
        harness
            .log()
            .contains("server rate-limited playback_feedback -- pausing for 2s")
    );
}

#[tokio::test]
async fn protocol_error_with_id_fails_that_pending() {
    let harness = Harness::new();
    let mut receiver = harness.pending("bad1");

    harness
        .json(r#"{"action":"protocol_error","reason":"oversize_field","field":"url","id":"bad1"}"#)
        .await;

    let result = done(&mut receiver).unwrap_or_else(|| panic!("still pending"));
    assert_eq!(result.reason.as_deref(), Some(fallback::PROTOCOL_ERROR));
    assert!(
        harness
            .log()
            .contains("server protocol_error reason=oversize_field field=url id=bad1")
    );
}

#[tokio::test]
async fn protocol_error_without_id_never_touches_pending() {
    let harness = Harness::new();
    let mut receiver = harness.pending("r1");

    harness
        .json(r#"{"action":"protocol_error","reason":"invalid_field","field":"kind"}"#)
        .await;

    assert!(done(&mut receiver).is_none());
}

#[tokio::test]
async fn resolved_frame_resets_the_backoff_and_completes_its_request() {
    let harness = Harness::new();
    harness
        .client
        .inner
        .reconnect_attempt
        .store(4, std::sync::atomic::Ordering::SeqCst);
    let mut receiver = harness.pending("r1");

    harness.json(r#"{"action":"resolved","id":"r1","url":"https://media.example/v.mp4","bytes_estimate":1234}"#)
        .await;

    let result = done(&mut receiver).unwrap_or_else(|| panic!("still pending"));
    assert_eq!(result.action, action::RESOLVED);
    assert_eq!(harness.client.reconnect_attempt(), 0);
    let frame: Value =
        serde_json::from_slice(&result.frame).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(frame["url"], "https://media.example/v.mp4");
}

#[tokio::test]
async fn fallback_frame_carries_reason_and_retry_hint_and_is_logged() {
    let harness = Harness::new();
    let mut receiver = harness.pending("r1");

    harness.json(r#"{"action":"fallback_native","id":"r1","reason":"discovery_in_progress","retry_after_ms":800}"#)
        .await;

    let result = done(&mut receiver).unwrap_or_else(|| panic!("still pending"));
    assert_eq!(
        result.reason.as_deref(),
        Some(fallback::DISCOVERY_IN_PROGRESS)
    );
    assert_eq!(result.retry_after_ms, Some(800));
    assert!(
        harness
            .log()
            .contains("[mesh] fallback_native id=r1 reason=discovery_in_progress")
    );
    assert_eq!(harness.output.text(), "");
}

#[tokio::test]
async fn unknown_action_is_discarded_with_a_warning() {
    let harness = Harness::new();

    harness.json(r#"{"action":"frobnicate"}"#).await;

    assert!(
        harness
            .log()
            .contains("unknown action -- discarding: frobnicate")
    );
}

#[tokio::test]
async fn repeated_parse_failures_warn_once_a_minute() {
    let harness = Harness::new();

    harness.json("{not json").await;
    harness.json("{still not json").await;

    let text = harness.log();
    assert_eq!(text.matches("frame parse failed").count(), 1, "{text}");
    assert!(text.contains("frame parse failed (json x1 in last min)"));
}

#[tokio::test]
async fn malformed_frames_do_not_log_payloads() {
    let harness = Harness::new();
    let secret = "private-stream-key";
    harness
        .json(&format!(
            r#"{{"url":"https://example.com/path?token={secret}","#
        ))
        .await;
    let mut binary = vec![0xc1];
    binary.extend_from_slice(secret.as_bytes());
    harness.binary(&binary).await;
    let output = format!("{}{}", harness.output.text(), harness.log());
    assert!(output.contains("frame parse failed"));
    assert!(!output.contains(secret), "{output}");
    assert!(!output.contains("example.com/path"), "{output}");
}

#[tokio::test]
async fn playback_quality_update_is_not_reported_as_unknown() {
    let harness = Harness::new();

    harness.json(r#"{"action":"playback_quality_update","correlation_id":"c1","delivered_height":1080,"resolved_height":1080}"#)
        .await;

    assert_eq!(harness.output.text(), "");
    assert!(
        harness
            .log()
            .contains("[mesh] playback quality cid=c1 delivered=1080p resolved=1080p")
    );
}

#[tokio::test]
async fn playback_quality_update_with_missing_or_odd_fields_stays_quiet() {
    for json in [
        r#"{"action":"playback_quality_update","correlation_id":"c1","delivered_height":720}"#,
        r#"{"action":"playback_quality_update","correlation_id":"c1","resolved_height":1080}"#,
        r#"{"action":"playback_quality_update","correlation_id":"c1","delivered_height":"tall","resolved_height":null}"#,
        r#"{"action":"playback_quality_update","correlation_id":7,"delivered_height":1080.5,"resolved_height":99999999999}"#,
        r#"{"action":"playback_quality_update"}"#,
    ] {
        let harness = Harness::new();
        harness.json(json).await;
        assert_eq!(harness.output.text(), "", "{json}");
    }
}

#[tokio::test]
async fn text_pong_advances_the_last_pong() {
    let harness = Harness::new();
    assert!(super::super::lock(&harness.client.inner.last_pong).is_none());

    harness.json(r#"{"action":"pong"}"#).await;

    assert!(super::super::lock(&harness.client.inner.last_pong).is_some());
}

#[tokio::test]
async fn binary_pong_advances_the_last_pong() {
    let harness = Harness::new();
    let before = Instant::now();

    harness
        .binary(&message_pack_frame(vec![message_pack_string(action::PONG)]))
        .await;

    assert!(
        super::super::lock(&harness.client.inner.last_pong)
            .is_some_and(|instant| instant >= before)
    );
    assert!(harness.log().contains("pong received via binary path"));
}

#[tokio::test]
async fn binary_ping_without_a_link_is_harmless() {
    let harness = Harness::new();

    harness
        .binary(&message_pack_frame(vec![message_pack_string(action::PING)]))
        .await;

    assert!(harness.log().contains("ping received via binary path"));
}

#[tokio::test]
async fn binary_unknown_action_falls_through_to_the_default() {
    let harness = Harness::new();

    harness
        .binary(&message_pack_frame(vec![message_pack_string(
            "frobnicate_widget",
        )]))
        .await;

    assert!(
        harness
            .log()
            .contains("unknown binary action -- discarding: frobnicate_widget")
    );
}

#[tokio::test]
async fn binary_control_frames_that_belong_on_text_are_flagged() {
    let harness = Harness::new();

    harness
        .binary(&message_pack_frame(vec![message_pack_string(
            action::RATE_LIMITED,
        )]))
        .await;

    assert!(
        harness
            .log()
            .contains("rate_limited received via binary path")
    );
}

#[tokio::test]
async fn binary_resolved_completes_its_request_with_a_json_frame() {
    let harness = Harness::new();
    let mut receiver = harness.pending("r1");
    let nil = rmpv::Value::Nil;

    harness
        .binary(&message_pack_frame(vec![
            message_pack_string(action::RESOLVED),
            message_pack_string("r1"),
            message_pack_string("https://media.example/v.mp4"),
            message_pack_string("yt-dlp"),
            nil.clone(),
            message_pack_string("mp4"),
            nil.clone(),
            nil.clone(),
            message_pack_string("http"),
            rmpv::Value::from(2),
            rmpv::Value::from(99),
            nil,
            rmpv::Value::from(1080),
        ]))
        .await;

    let result = done(&mut receiver).unwrap_or_else(|| panic!("still pending"));
    assert_eq!(result.action, action::RESOLVED);
    let frame: ResolveResponse =
        serde_json::from_slice(&result.frame).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(frame.url.as_deref(), Some("https://media.example/v.mp4"));
    assert_eq!(frame.container.as_deref(), Some("mp4"));
    assert_eq!(frame.resolved_height, Some(1080));
    assert_eq!(frame.bytes_estimate, Some(99));
}

#[tokio::test]
async fn binary_fallback_completes_its_request_with_the_reason() {
    let harness = Harness::new();
    let mut receiver = harness.pending("r1");

    harness
        .binary(&message_pack_frame(vec![
            message_pack_string(action::FALLBACK_NATIVE),
            message_pack_string("r1"),
            message_pack_string(fallback::WARP_DOWN),
            rmpv::Value::Nil,
            rmpv::Value::from(500),
        ]))
        .await;

    let result = done(&mut receiver).unwrap_or_else(|| panic!("still pending"));
    assert_eq!(result.reason.as_deref(), Some(fallback::WARP_DOWN));
    assert_eq!(result.retry_after_ms, Some(500));
    assert!(
        harness
            .log()
            .contains("reason=warp_down (server WARP egress unhealthy")
    );
}

#[tokio::test]
async fn broken_binary_frames_warn_once_per_kind_a_minute() {
    let harness = Harness::new();

    harness.binary(&[0xC1]).await;
    harness.binary(&[0xC1]).await;
    harness.binary(&message_pack_frame(vec![])).await;

    let text = harness.log();
    assert_eq!(
        text.matches("binary frame parse failed (binary:action peek")
            .count(),
        1,
        "{text}"
    );
    assert!(text.contains("empty msgpack array (count=0)"));
}

#[tokio::test]
async fn every_action_the_watchdog_receives_is_handled() {
    let contract: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/mesh/client_tests/mesh-contract.json"
    )))
    .unwrap_or_else(|error| panic!("{error}"));
    let samples = contract["json_samples"]
        .as_object()
        .unwrap_or_else(|| panic!("no samples"));
    let mut expected: Vec<&str> = contract["watchdog_received_actions"]
        .as_array()
        .unwrap_or_else(|| panic!("no actions"))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mut names: Vec<&str> = samples.keys().map(String::as_str).collect();
    expected.sort_unstable();
    names.sort_unstable();
    assert_eq!(expected, names);

    let mut problems = Vec::new();
    for (name, sample) in samples {
        let harness = Harness::v3(true);
        harness.json(sample.as_str().unwrap_or_default()).await;
        let output = harness.log();
        if output.contains("unknown action") || output.contains("parse failed") {
            problems.push(format!("{name}: {}", output.trim()));
        }
    }
    assert!(problems.is_empty(), "{problems:?}");
}

#[tokio::test(start_paused = true)]
async fn one_outage_with_ten_failed_attempts_prints_only_loss_and_recovery() {
    let harness = Harness::new();
    harness.client.inner.console_connected();
    assert_eq!(harness.output.text(), "  Connected to the server.\n");
    harness.output.0.lock().expect("capture lock").clear();
    harness
        .client
        .inner
        .report_failure("disconnected (error): test");
    for attempt in 1..=10 {
        harness
            .client
            .inner
            .reconnect_attempt
            .store(attempt, std::sync::atomic::Ordering::SeqCst);
        harness
            .client
            .inner
            .report_failure(&format!("attempt_{attempt}_failed"));
    }
    tokio::time::advance(Duration::from_secs(147)).await;
    harness.client.inner.console_connected();
    assert_eq!(
        harness.output.text(),
        "  Lost the connection to the server. Trying again...\n  Connected again after 2m 27s.\n"
    );
    let log = harness.log();
    for attempt in 1..=10 {
        assert_eq!(
            log.matches(&format!(
                "reconnect attempt {attempt} failed: attempt_{attempt}_failed"
            ))
            .count(),
            1
        );
    }
    harness.client.inner.shutdown.send_replace(true);
    harness.client.inner.console_disconnected();
    assert_eq!(harness.output.text().lines().count(), 2);
}

fn revocations(harness: &Harness) -> Arc<std::sync::Mutex<Vec<crate::mesh::client::Revocation>>> {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    harness.client.on_revocation(move |revocation| {
        sink.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(revocation.clone());
    });
    seen
}

#[tokio::test]
async fn an_unsolicited_fallback_frame_revokes_the_earlier_answer() {
    let harness = Harness::new();
    let seen = revocations(&harness);
    harness.json(r#"{"action":"fallback_native","id":"srv-7","correlation_id":"cid-7","source_url":"https://live.cdn4.io/ttfcvr/index.m3u8","reason":"playback_failed"}"#)
        .await;
    let got = seen
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    assert_eq!(
        got,
        vec![crate::mesh::client::Revocation {
            request_id: "srv-7".to_owned(),
            correlation_id: Some("cid-7".to_owned()),
            url: Some("https://live.cdn4.io/ttfcvr/index.m3u8".to_owned()),
            reason: Some(fallback::PLAYBACK_FAILED.to_owned()),
        }]
    );
    assert!(
        harness
            .log()
            .contains("[mesh] unsolicited fallback_native id=srv-7 cid=cid-7")
    );
}

#[tokio::test]
async fn a_fallback_for_a_pending_request_is_not_a_revocation() {
    let harness = Harness::new();
    let seen = revocations(&harness);
    let mut receiver = harness.pending("r1");
    harness
        .json(r#"{"action":"fallback_native","id":"r1","reason":"discovery_in_progress"}"#)
        .await;
    assert!(done(&mut receiver).is_some());
    assert_eq!(
        seen.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len(),
        0
    );
}

#[tokio::test]
async fn an_unsolicited_resolved_frame_is_not_a_revocation() {
    let harness = Harness::new();
    let seen = revocations(&harness);
    harness
        .json(r#"{"action":"resolved","id":"late","url":"https://media.example/v.mp4"}"#)
        .await;
    assert_eq!(
        seen.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len(),
        0
    );
}

#[tokio::test]
async fn a_server_revocation_frame_in_msgpack_carries_ids_and_source() {
    let harness = Harness::new();
    let seen = revocations(&harness);
    harness
        .binary(&message_pack_frame(vec![
            message_pack_string(action::FALLBACK_NATIVE),
            message_pack_string("req-1"),
            message_pack_string("playback_failed"),
            rmpv::Value::Nil,
            rmpv::Value::Nil,
            message_pack_string("cid-1"),
            message_pack_string("https://www.youtube.com/watch?v=abc"),
        ]))
        .await;
    let got = seen
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    assert_eq!(
        got,
        vec![crate::mesh::client::Revocation {
            request_id: "req-1".to_owned(),
            correlation_id: Some("cid-1".to_owned()),
            url: Some("https://www.youtube.com/watch?v=abc".to_owned()),
            reason: Some("playback_failed".to_owned()),
        }]
    );
}

#[tokio::test]
async fn an_unsolicited_binary_fallback_frame_revokes_by_request_id() {
    let harness = Harness::new();
    let seen = revocations(&harness);
    harness
        .binary(&message_pack_frame(vec![
            message_pack_string(action::FALLBACK_NATIVE),
            message_pack_string("srv-8"),
            message_pack_string(fallback::PLAYBACK_FAILED),
        ]))
        .await;
    let got = seen
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].request_id, "srv-8");
    assert_eq!(got[0].reason.as_deref(), Some(fallback::PLAYBACK_FAILED));
}

#[tokio::test]
async fn late_fallback_answers_to_timed_out_requests_are_not_revocations() {
    let harness = Harness::new();
    let seen = revocations(&harness);
    harness
        .json(r#"{"action":"fallback_native","id":"late-1","reason":"all_configs_failed"}"#)
        .await;
    harness
        .json(r#"{"action":"fallback_native","id":"late-2"}"#)
        .await;
    harness
        .binary(&message_pack_frame(vec![
            message_pack_string(action::FALLBACK_NATIVE),
            message_pack_string("late-3"),
            message_pack_string(fallback::CLIENT_DEADLINE_EXCEEDED),
        ]))
        .await;
    assert_eq!(
        seen.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len(),
        0
    );
    assert!(
        harness
            .log()
            .contains("[mesh] late fallback_native ignored id=late-1 reason=all_configs_failed")
    );
}

fn resolved_with_delivery(tail: Vec<rmpv::Value>) -> Vec<u8> {
    let mut items = vec![
        message_pack_string(action::RESOLVED),
        message_pack_string("r1"),
    ];
    items.extend(std::iter::repeat_n(rmpv::Value::Nil, 11));
    items.extend(tail);
    message_pack_frame(items)
}

async fn binary_resolved(harness: &Harness, frame: &[u8]) -> ResolveResponse {
    let mut receiver = harness.pending("r1");
    harness.binary(frame).await;
    let result = done(&mut receiver).unwrap_or_else(|| panic!("still pending"));
    serde_json::from_slice(&result.frame).unwrap_or_else(|error| panic!("{error}"))
}

#[tokio::test]
async fn binary_resolved_decodes_live_delivery_and_validated() {
    let harness = Harness::new();
    let present = resolved_with_delivery(vec![
        rmpv::Value::Boolean(true),
        message_pack_string("relay"),
        rmpv::Value::Boolean(false),
    ]);
    let frame = binary_resolved(&harness, &present).await;
    assert_eq!(frame.live, Some(true));
    assert_eq!(frame.delivery.as_deref(), Some("relay"));
    assert_eq!(frame.validated, Some(false));

    let nil = rmpv::Value::Nil;
    let frame = binary_resolved(
        &harness,
        &resolved_with_delivery(vec![nil.clone(), nil.clone(), nil]),
    )
    .await;
    assert_eq!(
        (frame.live, frame.delivery, frame.validated),
        (None, None, None)
    );

    let frame = binary_resolved(&harness, &resolved_with_delivery(Vec::new())).await;
    assert_eq!(
        (frame.live, frame.delivery, frame.validated),
        (None, None, None)
    );
}

#[tokio::test]
async fn binary_resolved_rejects_a_non_boolean_live_flag() {
    let harness = Harness::new();
    let mut receiver = harness.pending("r1");
    harness
        .binary(&resolved_with_delivery(vec![message_pack_string("yes")]))
        .await;
    assert!(done(&mut receiver).is_none());
}
