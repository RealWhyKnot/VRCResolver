use super::*;

#[tokio::test]
async fn proxied_player_failures_share_wrapper_dedupe_and_reopening_resets_it() {
    use std::sync::RwLock;
    use vrcr_shared::{first_party::FirstPartyPolicy, trust_gateway};
    use vrcr_watchdog::monitoring::vrclog::{MonitorDependencies, VrcLogMonitor};
    use vrcr_watchdog::stats::Stats;

    const PROXY: &str = "https://us1.vrcresolver.com/api/proxy/stream/video.mp4";
    for wrapper_first in [true, false] {
        let dir = TempDir::new().expect("test directory");
        let output = crate::common::mesh::Capture::default();
        let console = output.console();
        let stats = Arc::new(Stats::new(SystemTime::now()));
        let mesh = FakeMesh::always(Step::Reply {
            action: action::RESOLVED,
            reason: None,
            url: Some(PROXY),
            extra: None,
            retry_after_ms: None,
        });
        let ipc = Ipc::builder(Arc::clone(&mesh), console.clone(), Log::disabled())
            .stats(Arc::clone(&stats))
            .build();
        let policy = FirstPartyPolicy::default();
        let opened = trust_gateway::build(&policy, 51234, PROXY, Some("reopen"), "http")
            .expect("gateway URL");
        let mut dependencies = MonitorDependencies::new(
            Arc::<FakeMesh>::clone(&mesh),
            Arc::new(RwLock::new(policy)),
            console,
            Log::disabled(),
        );
        dependencies.stats = Some(stats);
        let mut monitor = VrcLogMonitor::new(dependencies, dir.path().to_owned());
        assert_eq!(monitor.canonical(&opened), PROXY);
        assert_ne!(PROXY, URL);
        assert_eq!(
            ask(&ipc, &request("avpro", "")).await["action"],
            action::RESOLVED
        );
        let notification = serde_json::json!({"action": action::WRAPPER_OG_FAILED, "url": URL, "reason": "timeout", "rid": "same-video"}).to_string();
        let started = SystemTime::now();
        for expected in 1..=2 {
            monitor.process_text(
                &format!("[AVProVideo] Opening {opened}\n"),
                SystemTime::now(),
            );
            if wrapper_first {
                exchange(&ipc, &notification).await;
            }
            monitor.process_text("[AVProVideo] Error: Loading failed\n", SystemTime::now());
            exchange(&ipc, &notification).await;
            exchange(&ipc, &notification).await;
            let text = output.text();
            assert_eq!(text.matches("Failed").count(), expected, "{text}");
            let sentence = if wrapper_first {
                "VRChat's own yt-dlp couldn't load it either."
            } else {
                "VRChat couldn't load the video."
            };
            assert_eq!(text.matches(sentence).count(), expected);
            let log = output.logs();
            assert_eq!(log.matches("[vrclog] load_failure ms=").count(), expected);
            assert_eq!(
                log.matches("[wrapper][warn] !! og also failed").count(),
                expected * if wrapper_first { 3 } else { 2 }
            );
            assert_eq!(mesh.resolves().len(), 1);
        }
        assert!(started.elapsed().expect("elapsed time") < Duration::from_secs(300));
    }
}

#[tokio::test]
async fn wrapper_and_player_failure_print_only_the_first_row_and_keep_both_logs() {
    use std::sync::RwLock;
    use vrcr_shared::first_party::FirstPartyPolicy;
    use vrcr_watchdog::monitoring::vrclog::{MonitorDependencies, VrcLogMonitor};
    use vrcr_watchdog::stats::Stats;

    for wrapper_first in [true, false] {
        let dir = TempDir::new().expect("test directory");
        let output = crate::common::mesh::Capture::default();
        let console = output.console();
        let mesh = FakeMesh::always(fallback_step(fallback::ALL_CONFIGS_FAILED));
        let stats = Arc::new(Stats::new(SystemTime::now()));
        let ipc = Ipc::builder(Arc::clone(&mesh), console.clone(), Log::disabled())
            .stats(Arc::clone(&stats))
            .build();
        let mut dependencies = MonitorDependencies::new(
            mesh,
            Arc::new(RwLock::new(FirstPartyPolicy::default())),
            console,
            Log::disabled(),
        );
        dependencies.stats = Some(stats);
        let mut monitor = VrcLogMonitor::new(dependencies, dir.path().to_owned());
        let notification = serde_json::json!({"action": action::WRAPPER_OG_FAILED, "url": URL, "reason": "timeout", "rid": "wrapper-run"}).to_string();
        for expected in 1..=2 {
            let reply = ask(&ipc, &request("avpro", "")).await;
            assert_eq!(reply["action"], action::FALLBACK_NATIVE);
            monitor.process_text(
                &format!("[AVProVideo] Opening {URL} (offset 0) with API MediaFoundation\n"),
                SystemTime::now(),
            );
            if wrapper_first {
                exchange(&ipc, &notification).await;
            }
            monitor.process_text("[AVProVideo] Error: Loading failed\n", SystemTime::now());
            exchange(&ipc, &notification).await;
            let text = output.text();
            assert_eq!(text.matches("Failed").count(), expected, "{text}");
            let first = if wrapper_first {
                "VRChat's own yt-dlp couldn't load it either."
            } else {
                "VRChat couldn't load the video."
            };
            let second = if wrapper_first {
                "VRChat couldn't load the video."
            } else {
                "VRChat's own yt-dlp couldn't load it either."
            };
            assert_eq!(text.matches(first).count(), expected);
            assert!(!text.contains(second));
            let log = output.logs();
            assert_eq!(log.matches("[vrclog] load_failure ms=").count(), expected);
            assert_eq!(
                log.matches("[wrapper][warn] !! og also failed").count(),
                expected * if wrapper_first { 2 } else { 1 }
            );
        }
    }
}

#[tokio::test]
async fn fallback_message_is_printed_once_across_resolve_and_wrapper_notification() {
    let message = "The video is private.";
    let mesh = FakeMesh::always(Step::Reply {
        action: action::FALLBACK_NATIVE,
        reason: Some(fallback::ALL_CONFIGS_FAILED),
        url: None,
        extra: Some(("public_message", message)),
        retry_after_ms: Some(123),
    });
    let output = crate::common::mesh::Capture::default();
    let console = output.console();
    let ipc = Ipc::builder(mesh, console, Log::disabled()).build();
    for expected in 1..=2 {
        let response = ask(&ipc, &request("avpro", "")).await;
        assert_eq!(response["action"], action::FALLBACK_NATIVE);
        assert_eq!(response["reason"], fallback::ALL_CONFIGS_FAILED);
        assert_eq!(response["retry_after_ms"], 123);
        assert!(response.get("public_message").is_none());
        let notification = serde_json::json!({
            "action": action::OG_FALLBACK_NOTIFY,
            "url": URL,
            "reason": og_reason::SERVER_FALLBACK_NATIVE,
            "rid": "wrapper-run",
            "public_message": response.get("public_message"),
        });
        exchange(&ipc, &notification.to_string()).await;
        let text = output.text();
        assert_eq!(text.matches(message).count(), expected);
        assert_eq!(text.matches("Skipped").count(), expected);
        assert_eq!(text.matches("[wrapper] !!").count(), 0);
        assert_eq!(text.lines().count(), expected);
        assert_eq!(output.logs().matches("[wrapper] !!").count(), expected);
        assert!(!text.contains("[wrapper][warn]"));
    }
    let standalone = serde_json::json!({
        "action": action::OG_FALLBACK_NOTIFY,
        "url": URL,
        "reason": og_reason::SERVER_FALLBACK_NATIVE,
        "rid": "another-wrapper",
        "public_message": message,
    });
    exchange(&ipc, &standalone.to_string()).await;
    assert_eq!(output.text().matches(message).count(), 3);
    assert!(
        output
            .logs()
            .contains("[wrapper][warn] The video is private.")
    );
}

#[test]
fn og_failed_detail_collapses_to_the_server_set() {
    for (input, want) in [
        (Some("cf_403"), "cf_403"),
        (Some("rate_limited"), "rate_limited"),
        (Some("sign_in_required"), "sign_in_required"),
        (Some("content_not_found"), "content_not_found"),
        (Some("unknown"), "unknown"),
        (Some("something_else"), "unknown"),
        (None, "unknown"),
    ] {
        assert_eq!(og_failed_detail_for(input), want);
    }
}

#[test]
fn player_labels_match_the_old_console() {
    let mut resolve_request = ResolveRequest {
        player: Some(Player::Unity),
        max_height: Some(720),
        ..ResolveRequest::default()
    };
    assert_eq!(framing::player_label(&resolve_request), "Unity 720p");
    resolve_request.player = Some(Player::AvPro);
    resolve_request.max_height = None;
    resolve_request.vrchat_format_arg = Some("(mp4/best)[height<=?1080][height>=?64]".to_owned());
    assert_eq!(framing::player_label(&resolve_request), "AVPro max");
    resolve_request.vrchat_format_arg = Some("best[height<=1440]".to_owned());
    assert_eq!(framing::player_label(&resolve_request), "AVPro 1440p");
    resolve_request.vrchat_format_arg = None;
    resolve_request.player = None;
    assert_eq!(framing::player_label(&resolve_request), "AVPro max");
}

#[test]
fn wrapper_event_detection_only_looks_at_the_head() {
    assert!(framing::looks_like_wrapper_event(
        "{\"action\":\"og_fallback_notify\"}"
    ));
    assert!(framing::looks_like_wrapper_event(
        "{\"action\":\"wrapper_og_failed\"}"
    ));
    let late = format!(
        "{{\"pad\":\"{}\",\"action\":\"wrapper_og_failed\"}}",
        "x".repeat(300)
    );
    assert!(!framing::looks_like_wrapper_event(&late));
    assert!(framing::is_localhost_youtube_url(
        "http://LOCALHOST.youtube.com:1234/x"
    ));
    assert!(!framing::is_localhost_youtube_url(
        "https://www.youtube.com/watch?v=a"
    ));
}

#[tokio::test]
async fn og_failed_notify_keeps_the_hint_and_blocks_og_for_that_url_only() {
    for (why, blocked) in [
        ("sign_in_required", true),
        ("cf_403", true),
        ("rate_limited", true),
        ("content_not_found", false),
        ("timeout", false),
    ] {
        let hint = Arc::new(OgFallbackHint::default());
        hint.record_load_failure("https://youtu.be/abcdefghijk");
        let mesh = FakeMesh::offline();
        let ipc = Ipc::builder(
            std::sync::Arc::clone(&mesh),
            Console::sink(),
            Log::disabled(),
        )
        .og_hint(std::sync::Arc::clone(&hint))
        .build();
        let line = format!(
            "{{\"action\":\"wrapper_og_failed\",\"url\":\"https://youtu.be/abcdefghijk\",\"reason\":\"{why}\",\"exit_code\":1,\"rid\":\"r1\"}}"
        );
        assert_eq!(exchange(&ipc, &line).await, "", "{why}");
        assert_eq!(hint.live_entry_count(), 1, "{why}");
        assert_eq!(
            hint.should_prefer_og("https://www.youtube.com/watch?v=abcdefghijk"),
            !blocked,
            "{why}"
        );
        assert_eq!(
            hint.is_og_blocked("https://www.youtube.com/watch?v=abcdefghijk"),
            blocked,
            "{why}"
        );
        assert!(
            !hint.is_og_blocked("https://www.youtube.com/watch?v=zzzzzzzzzzz"),
            "{why}"
        );
        let playback_feedback = mesh.feedback();
        assert_eq!(playback_feedback.len(), 1);
        assert_eq!(playback_feedback[0].kind, feedback::OG_FAILED);
        assert_eq!(
            playback_feedback[0].detail.as_deref(),
            Some(og_failed_detail_for(Some(why)))
        );
        assert_eq!(playback_feedback[0].correlation_id.as_deref(), Some("r1"));
        assert_eq!(
            playback_feedback[0].source_url.as_deref(),
            Some("https://youtu.be/abcdefghijk")
        );
    }
}

#[tokio::test]
async fn legacy_failure_previews_are_not_logged_and_feedback_is_preserved() {
    let directory = TempDir::new().expect("temporary log directory");
    let path = directory.path().join("ipc.log");
    let log = Log::to_file(&path);
    let console = Console::sink();
    console.tee_to(log.clone());
    let mesh = FakeMesh::offline();
    let ipc = Ipc::builder(Arc::clone(&mesh), console, log.clone()).build();
    let payload = serde_json::json!({
        "action": action::WRAPPER_OG_FAILED,
        "url": CACHED_MEDIA,
        "reason": "cf_403",
        "exit_code": 1,
        "elapsed_ms": 123,
        "rid": "legacy-failure",
        "error_preview": "cookie=private-cookie password=private-password bearer private-token"
    });
    assert_eq!(exchange(&ipc, &payload.to_string()).await, "");
    let feedback = mesh.feedback();
    let [event] = feedback.as_slice() else {
        panic!("one playback failure is reported");
    };
    assert_eq!(event.kind, feedback::OG_FAILED);
    assert_eq!(event.url, CACHED_MEDIA);
    assert_eq!(event.detail.as_deref(), Some("cf_403"));
    assert_eq!(event.correlation_id.as_deref(), Some("legacy-failure"));
    log.close();
    let text = std::fs::read_to_string(path).expect("IPC log");
    assert!(text.contains("wrapper_og_failed"));
    assert!(!text.contains("private-"), "{text}");
    assert!(!text.contains("preview="), "{text}");
}

#[tokio::test]
async fn og_failed_notify_evicts_the_cached_url() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = seeded_cache(&dir);
    let ipc = Ipc::builder(FakeMesh::offline(), Console::sink(), Log::disabled())
        .cache(std::sync::Arc::clone(&cache))
        .build();
    let line = format!(
        "{{\"action\":\"wrapper_og_failed\",\"url\":\"{CACHED_MEDIA}\",\"reason\":\"cf_403\",\"exit_code\":1}}"
    );
    exchange(&ipc, &line).await;
    assert_eq!(cache.count(), 0);
}

#[tokio::test]
async fn a_rejected_cache_hit_evicts_only_its_result_after_bundled_fallback() {
    let directory = TempDir::new().expect("cache directory");
    let cache = Arc::new(ResolveCache::new(
        directory.path().join("resolve_cache.json"),
        vrcr_watchdog::clock::system(),
        Log::disabled(),
    ));
    let rejected = "https://us1.vrcresolver.com/api/proxy/video.mp4?q=rejected";
    let mesh = FakeMesh::connected(vec![
        Step::Raw(Box::new(ResolveResponse {
            action: action::RESOLVED.to_owned(),
            url: Some(rejected.to_owned()),
            ..ResolveResponse::default()
        })),
        resolved_step(),
        resolved_step(),
    ]);
    let ipc = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
        .cache(Arc::clone(&cache))
        .emitted(Arc::new(vrcr_watchdog::emitted::EmittedUrls::default()))
        .build();
    let original = UNITY_720.replace("probe1", "original").replace(
        "\"maxHeight\":720",
        "\"maxHeight\":720,\"correlation_id\":\"original-correlation\"",
    );
    assert_eq!(ask(&ipc, &original).await["url"], rejected);
    let hit = ask(&ipc, UNITY_720).await;
    assert_eq!(hit["url"], rejected);
    assert_eq!(mesh.resolves().len(), 1);
    let other = UNITY_720.replace("probe1", "other").replace("720", "360");
    assert_eq!(ask(&ipc, &other).await["url"], MESH_MEDIA);
    let event = serde_json::json!({"action": "og_fallback_notify", "url": URL, "resolved_url": rejected, "request_id": "probe1", "rid": "unrelated-log-id", "reason": "avpro_incompatible"});
    assert_eq!(exchange(&ipc, &event.to_string()).await, "");
    assert_eq!(cache.count(), 1);
    assert!(cache.source_url_for_resolved(rejected).is_none());
    assert_eq!(
        cache.source_url_for_resolved(MESH_MEDIA).as_deref(),
        Some(URL)
    );
    let reports = mesh.feedback();
    let feedback = reports
        .iter()
        .find(|event| event.kind == feedback::RESOLVED_REJECTED)
        .expect("rejection feedback");
    assert_eq!(feedback.url, rejected);
    assert_eq!(feedback.source_url.as_deref(), Some(URL));
    assert_eq!(
        feedback.correlation_id.as_deref(),
        Some("original-correlation")
    );
    assert_eq!(
        ask(&ipc, &UNITY_720.replace("probe1", "next")).await["url"],
        MESH_MEDIA
    );
    assert_eq!(mesh.resolves().len(), 3);
}

#[tokio::test]
async fn og_fallback_notify_reports_rejected_urls_only() {
    for (why, reported) in [
        (og_reason::RESOLVED_URL_REJECTED, true),
        (og_reason::AVPRO_INCOMPATIBLE, true),
        (og_reason::PIPE_CONNECT_FAILED, false),
    ] {
        let mesh = FakeMesh::offline();
        let ipc = Ipc::builder(
            std::sync::Arc::clone(&mesh),
            Console::sink(),
            Log::disabled(),
        )
        .build();
        let line = format!(
            "{{\"action\":\"og_fallback_notify\",\"url\":\"{URL}\",\"reason\":\"{why}\",\"elapsed_ms\":12,\"rid\":\"r9\",\"public_message\":\"hi\"}}"
        );
        assert_eq!(exchange(&ipc, &line).await, "");
        let playback_feedback = mesh.feedback();
        assert_eq!(playback_feedback.len(), usize::from(reported), "{why}");
        if reported {
            assert_eq!(playback_feedback[0].kind, feedback::RESOLVED_REJECTED);
            assert_eq!(playback_feedback[0].detail.as_deref(), Some(why));
        }
    }
}

#[tokio::test]
async fn bundled_failure_is_one_plain_row_with_technical_detail_in_the_log() {
    let output = crate::common::mesh::Capture::default();
    let ipc = Ipc::builder(FakeMesh::offline(), output.console(), Log::disabled()).build();
    exchange(&ipc, r#"{"action":"wrapper_og_failed","url":"https://youtube.com/watch?v=secret","reason":"content_not_found","exit_code":1}"#).await;
    assert_eq!(
        output.text(),
        format!(
            "  Failed     {:<28}VRChat's own yt-dlp couldn't load it either.\n",
            "youtube.com"
        )
    );
    assert!(output.logs().contains("reason=content_not_found exit=1"));
    assert!(!output.text().contains("secret"));
}
