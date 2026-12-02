use vrcr_watchdog::diagnostics::{FailureContext, PlaybackSignals, apply_signals};
use vrcr_watchdog::mesh::frames::{PlaybackFeedback, playback_feedback_payload};

use super::*;

const GATEWAY: &str = "https://localhost.youtube.com:51234/play/player-one/index.m3u8";

fn payload(
    context: &FailureContext,
    signals: Option<&PlaybackSignals>,
    detail: &str,
) -> serde_json::Value {
    let json = playback_feedback_payload(PlaybackFeedback {
        url: GATEWAY,
        kind: "silent_stall",
        ms_since_open: 12_000,
        client_id: "existing-client",
        correlation_id: None,
        source_url: None,
        timestamp: now(1),
        delivered_height: None,
        detail: Some(detail),
        context: Some(context),
        signals,
    });
    serde_json::from_str(&json).expect("feedback")
}

fn wrapped(stall_reason: Option<&'static str>) -> PlaybackSignals {
    PlaybackSignals {
        player: "avpro",
        gateway_wrapped: true,
        relay_contacted: false,
        audio_missing: false,
        stall_reason,
    }
}

#[test]
fn silent_stall_without_relay_contact_reports_no_request() {
    let mut context = FailureContext {
        source: "unknown".to_owned(),
        ..Default::default()
    };
    apply_signals(&mut context, &wrapped(None));
    let value = payload(&context, Some(&wrapped(None)), "silent_stall");
    assert_eq!(value["relay_contacted"], false);
    assert_eq!(value["relay_stage"], "no_request");
    assert_eq!(value["failure_source"], "player");
    assert_eq!(value["player"], "avpro");
    assert_eq!(value["gateway_wrapped"], true);
    assert_eq!(value["detail"], "source=player status=0 error=silent_stall");
}

#[test]
fn silent_stall_on_a_direct_url_reports_direct() {
    let mut context = FailureContext::default();
    let signals = PlaybackSignals {
        gateway_wrapped: false,
        ..wrapped(None)
    };
    apply_signals(&mut context, &signals);
    assert_eq!(context.relay_stage, "direct");
}

#[test]
fn silent_stall_with_a_request_in_flight_reports_inflight() {
    let playback = PlaybackLog::default();
    let (console, _) = output();
    playback.begin_request(
        "/play/player-one/index.m3u8",
        TARGET,
        "relay-one",
        now(1),
        &console,
    );
    let mut context = playback.context(GATEWAY).expect("context");
    assert!(context.relay_contacted);
    assert_eq!(context.relay_inflight, 1);
    assert_eq!(context.relay_stage, "inflight");
    apply_signals(&mut context, &wrapped(None));
    let value = payload(&context, Some(&wrapped(None)), "silent_stall");
    assert_eq!(value["relay_contacted"], true);
    assert_eq!(value["relay_inflight"], 1);
    assert_eq!(value["relay_stage"], "inflight");
    assert_eq!(value["failure_source"], "relay");
}

#[test]
fn silent_stall_after_a_pre_upstream_failure_keeps_the_player_status() {
    for (failure, player_status, stage) in [
        ("upstream_timeout", 504, "headers_timeout"),
        ("connect_error", 502, "upstream_error"),
    ] {
        let playback = PlaybackLog::default();
        let (console, _) = output();
        let mut request = sample(0);
        request.player_status = player_status;
        request.bytes_sent = 0;
        request.failure = Some(failure.to_owned());
        playback.request(&request, "", now(1), &console);
        let context = playback.context(GATEWAY).expect("context");
        assert_eq!(context.upstream_status, 0);
        assert_eq!(context.player_status, player_status);
        assert_eq!(context.relay_failure.as_deref(), Some(failure));
        assert_eq!(context.relay_stage, stage);
        assert_eq!(context.relay_requests, 1);
        let value = payload(&context, None, "silent_stall");
        assert_eq!(value["failure_source"], "network");
        assert_eq!(value["upstream_status"], 0);
        assert_eq!(value["player_status"], player_status);
        assert_eq!(value["relay_failure"], failure);
        assert_eq!(value["relay_stage"], stage);
        assert_eq!(
            value["detail"],
            "source=network status=0 error=silent_stall"
        );
    }
}

#[test]
fn context_falls_back_to_the_playback_id_query_and_source_url() {
    let playback = PlaybackLog::default();
    let (console, _) = output();
    resolve(&playback, &console);
    playback.request(&sample(200), "", now(2), &console);
    let by_query = playback
        .context("https://media.example/other.m3u8?playback_id=player-one")
        .expect("context by playback id");
    assert_eq!(by_query.relay_stage, "served");
    assert_eq!(by_query.bytes_sent, 100);
    let by_source = playback.context(SOURCE).expect("context by source");
    assert_eq!(by_source.playback_id, "resolve-one");
}

#[test]
fn feedback_carries_every_structured_field_and_a_short_detail() {
    let context = FailureContext {
        playback_id: "resolve-one".to_owned(),
        request_id: "relay-one".to_owned(),
        stream_id: "wk_fixture".to_owned(),
        source: "network".to_owned(),
        relay_contacted: true,
        relay_stage: "body_stalled".to_owned(),
        relay_failure: Some("body_idle_timeout".to_owned()),
        player_status: 200,
        upstream_status: 200,
        relay_requests: 7,
        relay_inflight: 0,
        bytes_sent: 4_096,
        ..Default::default()
    };
    let signals = PlaybackSignals {
        audio_missing: true,
        ..wrapped(Some("no_audio"))
    };
    let value = payload(
        &context,
        Some(&signals),
        "[AVProVideo] Error: Loading failed ErrorCode: 0x80004005 username=secret",
    );
    for (field, expected) in [
        ("failure_source", "network"),
        ("player_error", "loading_failed"),
        ("error_code", "0x80004005"),
        ("relay_stage", "body_stalled"),
        ("relay_failure", "body_idle_timeout"),
        ("player", "avpro"),
        ("stall_reason", "no_audio"),
    ] {
        assert_eq!(value[field], expected, "{field}");
    }
    for (field, expected) in [
        ("upstream_status", 200),
        ("player_status", 200),
        ("relay_requests", 7),
        ("relay_inflight", 0),
        ("bytes_sent", 4_096),
    ] {
        assert_eq!(value[field], expected, "{field}");
    }
    for (field, expected) in [
        ("relay_contacted", true),
        ("gateway_wrapped", true),
        ("audio_missing", true),
    ] {
        assert_eq!(value[field], expected, "{field}");
    }
    let detail = value["detail"].as_str().expect("detail");
    assert!(detail.len() <= 64);
    assert!(detail.starts_with("source=network status=200 error=loading_failed"));
    assert!(!value.to_string().contains("secret"));
}
