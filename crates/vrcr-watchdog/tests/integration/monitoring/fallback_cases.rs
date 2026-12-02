use super::*;
use vrcr_watchdog::emitted::{EmittedUrls, Origin};

const OTHER: &str = "https://other.example.com/clip.mp4";

fn failures(rig: &Rig) -> Vec<Feedback> {
    rig.sink
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .filter(|feedback| feedback.kind == feedback::LOAD_FAILURE)
        .cloned()
        .collect()
}

fn with_emitted(rig: &Rig) -> (VrcLogMonitor, Arc<EmittedUrls>) {
    let emitted = Arc::new(EmittedUrls::new(rig.clock.now()));
    emitted.remember(
        PLAYBACK,
        &Origin {
            source_url: SOURCE.to_owned(),
            correlation_id: Some("req-9".to_owned()),
        },
    );
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
    dependencies.emitted = Some(Arc::clone(&emitted));
    (rig.monitor_with(dependencies), emitted)
}

fn hint(rig: &Rig) -> &OgFallbackHint {
    rig.hint.as_deref().unwrap_or_else(|| panic!("hint"))
}

#[test]
fn a_load_failure_within_thirty_five_seconds_belongs_to_the_open() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(ms(34_000));
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    assert_eq!(
        rig.sink.all(),
        vec![(PLAYBACK.to_owned(), feedback::LOAD_FAILURE, 34_000, None)]
    );
}

#[test]
fn a_load_failure_with_nothing_open_is_logged_not_dropped() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    assert_eq!(rig.sink.all().len(), 0);
    assert!(
        rig.file_log()
            .contains("[vrclog] load_failure with no open video error=")
    );
}

#[test]
fn a_mid_stream_error_after_playback_started_is_reported_without_going_native() {
    let rig = Rig::new().with_cache();
    let (mut monitor, _) = with_emitted(&rig);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    assert!(!monitor.stall_armed());
    rig.clock.advance(secs(90));
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    let failed = failures(&rig);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].ms_since_open, 90_000);
    assert!(!hint(&rig).should_prefer_og(SOURCE));
}

#[test]
fn world_player_errors_count_as_load_failures() {
    for (line, detail) in [
        (
            "2026.11.20 21:04:11 Error      -  [ProTV] TVManager (Main TV)] Video Error: PlayerError",
            "protv_player_error",
        ),
        (
            "2026.11.20 21:04:11 Log        -  nowplaying {\"type\":\"mediaError\",\"errorMsg\":\"Livestream has stopped.\"}",
            "protv_media_error",
        ),
        (
            "2026.11.20 21:04:11 Log        -  [VideoTXL:AVPro-2] Video error event: PlayerError",
            "videotxl_player_error",
        ),
        (
            "2026.11.20 21:04:11 Log        -  [VideoTXL:SyncPlayer] Error code: Player Error",
            "videotxl_player_error",
        ),
        (
            "2026.11.20 21:04:11 Log        -  [USharpVideo] Video failed",
            "usharpvideo_error",
        ),
    ] {
        let rig = Rig::new();
        let mut monitor = rig.monitor();
        rig.feed(
            &mut monitor,
            &format!("[AVProVideo] Opening {PLAYBACK}\n{line}\n"),
        );
        let failed = failures(&rig);
        assert_eq!(failed.len(), 1, "{line}");
        assert_eq!(failed[0].detail.as_deref(), Some(detail), "{line}");
    }
}

#[test]
fn a_world_player_error_replaces_a_generic_video_playback_error() {
    for (generic, world, detail) in [
        (
            "[Video Playback] ERROR: something broke",
            "[ProTV] TVManager (Main TV)] Video Error: PlayerError",
            "protv_player_error",
        ),
        (
            "[Video Playback] ERROR: something broke",
            "[VideoTXL:AVPro-2] Video error event: PlayerError",
            "videotxl_player_error",
        ),
        (
            "WindowsVideoMedia error 0xc00d36c4 while reading https://media.example/video.mp4",
            "[ProTV] TVManager (Main TV)] Video Error: PlayerError",
            "unity_media_error,code=0xc00d36c4",
        ),
    ] {
        let rig = Rig::new();
        let mut monitor = rig.monitor();
        rig.feed(
            &mut monitor,
            &format!("[AVProVideo] Opening {PLAYBACK}\n{generic}\n{world}\n"),
        );
        let failed = failures(&rig);
        assert_eq!(failed.len(), 1, "{world}");
        assert_eq!(failed[0].detail.as_deref(), Some(detail), "{world}");
    }
}

#[test]
fn one_failure_reported_by_avpro_and_the_world_is_counted_once() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    rig.feed(
        &mut monitor,
        &format!(
            "[AVProVideo] Opening {PLAYBACK}\n[AVProVideo] Error: Loading failed\n[VideoTXL:AVPro-2] Video error event: PlayerError\n"
        ),
    );
    assert_eq!(failures(&rig).len(), 1);
}

#[test]
fn rate_limit_errors_are_not_load_failures() {
    for line in [
        "[ProTV] TVManager (Main TV)] Video Error: RateLimited",
        "[VideoTXL:SyncPlayer] Error code: Player Error (Rate limited)",
        "[VideoTXL:AVPro-2] Video error event: PlayerError RateLimited",
    ] {
        let rig = Rig::new();
        let mut monitor = rig.monitor();
        rig.feed(
            &mut monitor,
            &format!("[AVProVideo] Opening {PLAYBACK}\n{line}\n"),
        );
        assert_eq!(failures(&rig).len(), 0, "{line}");
        assert!(monitor.stall_armed(), "{line}");
    }
}

#[test]
fn load_url_announcements_keep_the_stall_watchdog_armed() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    rig.feed(
        &mut monitor,
        &format!(
            "[AVProVideo] Opening {PLAYBACK}\n[VideoTXL:AVPro-2] Load Url: {OTHER}\nNow Playing: {OTHER}\n"
        ),
    );
    assert!(monitor.stall_armed());
    rig.feed(
        &mut monitor,
        &format!("[VideoTXL:AVPro-2] Load Url: {PLAYBACK}\n"),
    );
    assert!(monitor.stall_armed());
}

#[test]
fn even_a_matching_now_playing_announcement_needs_decode_evidence() {
    let rig = Rig::new();
    let (mut monitor, _) = with_emitted(&rig);
    rig.feed(
        &mut monitor,
        &format!("[AVProVideo] Opening {PLAYBACK}\nNow Playing: {SOURCE}\n"),
    );
    assert!(monitor.stall_armed());
}

#[test]
fn emitted_urls_attribute_failures_to_their_source_and_request() {
    let rig = Rig::new().with_cache();
    let (mut monitor, _) = with_emitted(&rig);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    assert!(hint(&rig).should_prefer_og(SOURCE));
    assert!(hint(&rig).should_prefer_og("https://virtualfilm.institute/watch?v=abc&utm_source=x"));
    let failed = failures(&rig);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].correlation_id.as_deref(), Some("req-9"));
    assert_eq!(failed[0].source_url.as_deref(), Some(SOURCE));
}

#[test]
fn confirmed_playback_through_our_route_clears_the_failure_hint() {
    let rig = Rig::new().with_cache();
    let (mut monitor, _) = with_emitted(&rig);
    hint(&rig).record_load_failure(SOURCE);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    assert!(!hint(&rig).should_prefer_og(SOURCE));
    assert!(rig.file_log().contains("failure hint cleared"));
}

#[test]
fn confirmed_avpro_playback_clears_the_unity_route() {
    let rig = Rig::new().with_cache();
    let (mut monitor, _) = with_emitted(&rig);
    hint(&rig).record_non_avpro_rejection(SOURCE);
    assert!(hint(&rig).prefers_unity(SOURCE));
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    assert!(hint(&rig).prefers_unity(SOURCE));
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    assert!(!hint(&rig).prefers_unity(SOURCE));
    assert!(rig.file_log().contains("Unity route cleared"));
}

#[test]
fn starting_playback_alone_does_not_clear_the_failure_hint() {
    let rig = Rig::new().with_cache();
    let (mut monitor, _) = with_emitted(&rig);
    hint(&rig).record_load_failure(SOURCE);
    rig.feed(
        &mut monitor,
        &format!("[AVProVideo] Opening {PLAYBACK}\n[AVProVideo] Using playback path: MF\n"),
    );
    assert!(hint(&rig).should_prefer_og(SOURCE));
}

#[test]
fn another_screens_world_error_does_not_blame_the_playing_video() {
    let rig = Rig::new().with_cache();
    let (mut monitor, _) = with_emitted(&rig);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.feed(&mut monitor, "[AVProVideo] Using playback path: MF\n");
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    rig.clock.advance(secs(90));
    rig.feed(
        &mut monitor,
        "2026.11.20 21:04:11 Error      -  [ProTV] TVManager (Screen B)] Video Error: PlayerError\n",
    );
    rig.feed(
        &mut monitor,
        "2026.11.20 21:04:12 Log        -  [VideoTXL:AVPro-2] Video error event: PlayerError\n",
    );
    assert_eq!(failures(&rig).len(), 0);
    assert!(!hint(&rig).should_prefer_og(SOURCE));
    assert!(
        rig.file_log()
            .contains("[vrclog] world player error with no open video")
    );
}

#[test]
fn a_media_error_outside_protv_now_playing_is_not_a_player_error() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    rig.feed(
        &mut monitor,
        &format!(
            "[AVProVideo] Opening {PLAYBACK}\n2026.11.20 21:04:11 Log        -  [Chat] {{\"type\":\"mediaError\"}}\n"
        ),
    );
    assert_eq!(failures(&rig).len(), 0);
}

const RELAY_UPSTREAM: &str = "https://cdn.example.com/stream/index.m3u8";
const RELAY_PATH: &str = "/play/relay-7/index.m3u8";

fn relay_stats(rig: &Rig) -> Arc<Stats> {
    let stats = Arc::new(Stats::new(rig.now()));
    let console = rig.output.console();
    let request = vrcr_shared::wire::ResolveRequest {
        id: "req-relay".to_owned(),
        url: SOURCE.to_owned(),
        ..Default::default()
    };
    stats.playback.resolving(&request, rig.now(), &console);
    stats.playback.resolved(
        &request,
        &ResolveResponse {
            id: request.id.clone(),
            action: action::RESOLVED.to_owned(),
            url: Some(RELAY_UPSTREAM.to_owned()),
            ..ResolveResponse::default()
        },
        vrcr_watchdog::diagnostics::ResolveDelivery {
            cached: false,
            retried: false,
            bytes: 0,
        },
        rig.now(),
        &console,
    );
    stats.playback.begin_request(
        RELAY_PATH,
        RELAY_UPSTREAM,
        "relay-req-1",
        rig.now(),
        &console,
    );
    stats
}

#[test]
fn a_confirmed_relay_play_clears_the_failure_hint_and_its_strikes() {
    let rig = Rig::new().with_cache();
    let stats = relay_stats(&rig);
    assert_eq!(
        stats.playback.source_for_path(RELAY_PATH).as_deref(),
        Some(SOURCE)
    );
    assert_eq!(
        stats
            .playback
            .source_for_path("/play/relay-unknown/index.m3u8"),
        None
    );
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
    dependencies.stats = Some(Arc::clone(&stats));
    let mut monitor = rig.monitor_with(dependencies);
    hint(&rig).record_load_failure(SOURCE);
    assert!(hint(&rig).should_prefer_og(SOURCE));
    assert_eq!(hint(&rig).strikes(SOURCE), 1);

    rig.feed(
        &mut monitor,
        "[AVProVideo] Opening https://localhost.youtube.com:4443/play/relay-unknown/index.m3u8\n",
    );
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    assert!(hint(&rig).should_prefer_og(SOURCE));
    assert_eq!(hint(&rig).strikes(SOURCE), 1);

    rig.feed(
        &mut monitor,
        &format!("[AVProVideo] Opening https://localhost.youtube.com:4443{RELAY_PATH}\n"),
    );
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    assert!(!hint(&rig).should_prefer_og(SOURCE));
    assert_eq!(hint(&rig).strikes(SOURCE), 0);
    assert!(rig.file_log().contains("failure hint cleared"));
}

const UNITY_SOURCE: &str = "https://youtu.be/cNqBfNFZGKQ?si=abc";

fn unity_error(url: &str) -> String {
    format!("2026.11.24 19:04:06 Warning    -  [ACO_Bgm] error PlayerError {url}\n")
}

fn requested(rig: &Rig, url: &str) -> (VrcLogMonitor, Arc<Stats>) {
    let stats = Arc::new(Stats::new(rig.now()));
    stats.playback.record_resolve_request(url, rig.now());
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
    dependencies.stats = Some(Arc::clone(&stats));
    (rig.monitor_with(dependencies), stats)
}

#[test]
fn a_unity_player_error_routes_the_next_resolve_to_unity_then_native() {
    let rig = Rig::new().with_cache();
    let (mut monitor, stats) = requested(&rig, UNITY_SOURCE);
    rig.feed(&mut monitor, &unity_error(UNITY_SOURCE));
    let failed = failures(&rig);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].detail.as_deref(), Some("world_player_error"));
    assert_eq!(failed[0].source_url.as_deref(), Some(UNITY_SOURCE));
    assert!(hint(&rig).prefers_unity(UNITY_SOURCE));
    assert!(!hint(&rig).should_prefer_og(UNITY_SOURCE));
    assert!(rig.output.logs().contains("player=non_avpro"));
    assert!(rig.output.logs().contains("next=unity"));

    hint(&rig).unity_served(UNITY_SOURCE, "https://media.example/unity.mp4");
    rig.clock.advance(secs(20));
    stats
        .playback
        .record_resolve_request(UNITY_SOURCE, rig.now());
    rig.feed(&mut monitor, &unity_error(UNITY_SOURCE));
    assert!(hint(&rig).should_prefer_og(UNITY_SOURCE));
    assert!(rig.output.logs().contains("next=native og_hint="));
}

#[test]
fn a_wrapped_unity_player_error_rejects_only_the_delivered_candidate_once() {
    const UNITY_MEDIA: &str = "https://us1.vrcresolver.com/api/proxy/video.mp4?q=unity";
    let rig = Rig::new().with_cache();
    let emitted = Arc::new(EmittedUrls::new(rig.clock.now()));
    emitted.remember(
        UNITY_MEDIA,
        &Origin {
            source_url: SOURCE.to_owned(),
            correlation_id: Some("unity-id".to_owned()),
        },
    );
    let stats = Arc::new(Stats::new(rig.now()));
    stats.playback.record_resolve_request(SOURCE, rig.now());
    let mut monitor = {
        let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
        dependencies.stats = Some(stats);
        dependencies.emitted = Some(emitted);
        rig.monitor_with(dependencies)
    };
    rig.store(UNITY_MEDIA);
    hint(&rig).unity_served(SOURCE, UNITY_MEDIA);
    let wrapped = trust_gateway::build(
        &FirstPartyPolicy::default(),
        51234,
        UNITY_MEDIA,
        Some("s1"),
        "http",
    )
    .expect("first-party gateway URL");
    assert_eq!(monitor.canonical(&wrapped), UNITY_MEDIA);
    rig.feed(&mut monitor, &unity_error(&wrapped));
    rig.feed(&mut monitor, &unity_error(&wrapped));
    assert_eq!(failures(&rig).len(), 1);
    assert_eq!(failures(&rig)[0].url, UNITY_MEDIA);
    assert_eq!(failures(&rig)[0].source_url.as_deref(), Some(SOURCE));
    assert_eq!(
        failures(&rig)[0].correlation_id.as_deref(),
        Some("unity-id")
    );
    assert!(!rig.cached(UNITY_MEDIA));
    assert!(hint(&rig).should_prefer_og(SOURCE));
    assert_eq!(hint(&rig).strikes(SOURCE), 1);
}

#[test]
fn a_previous_players_error_cannot_reject_the_delivered_unity_candidate() {
    const UNITY_MEDIA: &str = "https://us1.vrcresolver.com/api/proxy/video.mp4?q=unity";
    let rig = Rig::new().with_cache();
    let emitted = Arc::new(EmittedUrls::new(rig.clock.now()));
    let origin = Origin {
        source_url: SOURCE.to_owned(),
        correlation_id: Some("fixture-id".to_owned()),
    };
    emitted.remember(PLAYBACK, &origin);
    emitted.remember(UNITY_MEDIA, &origin);
    let stats = Arc::new(Stats::new(rig.now()));
    stats.playback.record_resolve_request(SOURCE, rig.now());
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
    dependencies.stats = Some(stats);
    dependencies.emitted = Some(emitted);
    let mut monitor = rig.monitor_with(dependencies);
    rig.feed(&mut monitor, &unity_error(PLAYBACK));
    rig.feed(&mut monitor, &unity_error(PLAYBACK));
    assert_eq!(failures(&rig).len(), 1);
    assert!(!hint(&rig).should_prefer_og(SOURCE));

    rig.store(UNITY_MEDIA);
    hint(&rig).unity_served(SOURCE, UNITY_MEDIA);
    rig.clock.advance(secs(20));
    rig.feed(&mut monitor, &unity_error(PLAYBACK));
    assert!(rig.cached(UNITY_MEDIA));
    assert_eq!(failures(&rig).len(), 1);
    assert!(!hint(&rig).should_prefer_og(SOURCE));

    rig.feed(&mut monitor, &unity_error(UNITY_MEDIA));
    rig.feed(&mut monitor, &unity_error(UNITY_MEDIA));
    assert_eq!(failures(&rig).len(), 2);
    assert_eq!(failures(&rig)[1].url, UNITY_MEDIA);
    assert!(!rig.cached(UNITY_MEDIA));
    assert!(hint(&rig).should_prefer_og(SOURCE));
    assert_eq!(hint(&rig).strikes(SOURCE), 1);
}

#[test]
fn a_player_error_for_a_video_we_never_resolved_does_not_blame_the_open_one() {
    for line in [
        unity_error(OTHER),
        format!("[ProTV] Video Error: PlayerError {OTHER}\n"),
        format!("[VideoTXL] Video error event: PlayerError {OTHER}\n"),
        format!("[USharpVideo] video failed {OTHER}\n"),
    ] {
        let rig = Rig::new().with_cache();
        rig.store(PLAYBACK);
        let (mut monitor, _) = with_emitted(&rig);
        rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
        let deadline = monitor.next_deadline();
        rig.feed(&mut monitor, &line);
        assert!(failures(&rig).is_empty(), "{line}");
        assert_eq!(monitor.next_deadline(), deadline, "{line}");
        assert!(rig.cached(PLAYBACK), "{line}");
        assert!(!hint(&rig).should_prefer_og(SOURCE), "{line}");
        assert!(!hint(&rig).prefers_unity(OTHER), "{line}");
    }
}

#[test]
fn a_player_error_naming_the_open_avpro_video_still_counts() {
    let rig = Rig::new().with_cache();
    let (mut monitor, _) = requested(&rig, PLAYBACK);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.feed(&mut monitor, &unity_error(PLAYBACK));
    let failed = failures(&rig);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].detail.as_deref(), Some("world_player_error"));
    assert!(!hint(&rig).prefers_unity(PLAYBACK));
}

#[test]
fn a_generic_player_error_without_a_url_does_not_blame_the_open_video() {
    let rig = Rig::new().with_cache();
    let (mut monitor, _) = with_emitted(&rig);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.feed(
        &mut monitor,
        "2026.11.24 19:04:06 Warning    -  [ACO_Bgm] error PlayerError\n",
    );
    assert_eq!(failures(&rig).len(), 0);
    assert!(monitor.stall_armed());
    assert!(!hint(&rig).should_prefer_og(SOURCE));
}

#[test]
fn an_explicit_old_stream_error_preserves_the_replacement_play() {
    for scheme in ["rtspt", "rtsp", "rtsps", "rtmp", "rtmps"] {
        let rig = Rig::new().with_cache();
        let (mut monitor, _) = with_emitted(&rig);
        rig.store(PLAYBACK);
        rig.feed(&mut monitor, &format!("[AVProVideo] Opening {scheme}://stream.example/old\n[AVProVideo] Opening {PLAYBACK}\n"));
        let deadline = monitor.next_deadline();
        rig.feed(
            &mut monitor,
            &format!("[VideoTXL] Video error event: PlayerError {scheme}://stream.example/old\n"),
        );
        assert!(failures(&rig).is_empty(), "{scheme}");
        assert_eq!(monitor.next_deadline(), deadline, "{scheme}");
        assert!(rig.cached(PLAYBACK), "{scheme}");
        assert!(!hint(&rig).should_prefer_og(SOURCE), "{scheme}");
        rig.feed(&mut monitor, &format!("[AVProVideo] Opening {scheme}://stream.example/current\n[VideoTXL] Video error event: PlayerError {scheme}://stream.example/current\n"));
        assert_eq!(failures(&rig).len(), 1, "{scheme}");
    }
}
