use super::*;

#[test]
fn hitch_golden_analyze() {
    let hitch_detector = HitchDetector::new();
    let now = utc(1_790_769_600);
    let lazy = "https://us1.vrcresolver.com/api/proxy/lazy-hls/wk_s1/seg_000010.ts";
    assert!(
        hitch_detector
            .analyze(&sample("POST", "/a/seg.ts", lazy, 500, 9000, 9000), now)
            .is_none()
    );
    assert!(
        hitch_detector
            .analyze(
                &sample("GET", "/a/x.bin", "https://h/x.bin", 500, 9000, 9000),
                now
            )
            .is_none()
    );
    assert!(
        hitch_detector
            .analyze(
                &sample("GET", "/a/seg.ts", "https://h/p/seg.ts", 200, 10, 20),
                now
            )
            .is_none()
    );
    assert!(
        hitch_detector
            .analyze(
                &sample("get", "/a/m.m3u8", "https://h/p/m.m3u8", 200, 1999, 2499),
                now
            )
            .is_none()
    );

    let mut timing_sample = sample(
        "GET",
        "/a/seg.ts",
        "https://h/p/seg.ts?x=1",
        503,
        1500,
        2500,
    );
    timing_sample.lazy_wait_ms = 1000;
    timing_sample.failure = Some("timeout".to_owned());
    let diagnostic = hitch_detector
        .analyze(&timing_sample, now)
        .unwrap_or_else(|| panic!("diagnostic"));
    assert_eq!(diagnostic.kind, "segment");
    assert_eq!(
        diagnostic.reasons,
        "segment-http-503,segment-timeout,slow-upstream-headers,slow-segment-total,server-generation-wait"
    );
    assert_eq!(
        (
            diagnostic.stream_id.as_str(),
            diagnostic.segment,
            diagnostic.previous_segment,
            diagnostic.gap_ms,
            diagnostic.header_ms,
            diagnostic.total_ms
        ),
        ("-", -1, -1, -1, 1500, 2500)
    );

    let hitch_diagnostic = hitch_detector
        .analyze(
            &sample("GET", "/a/seg.m4s", "not a url", 200, 10, 2500),
            now,
        )
        .unwrap_or_else(|| panic!("diagnostic"));
    assert_eq!(
        (hitch_diagnostic.kind, hitch_diagnostic.reasons.as_str()),
        ("segment", "slow-segment-total")
    );

    let mut timing_sample = sample(
        "GET",
        "/a/m.m3u8",
        "https://h/p/m.m3u8?q=1",
        404,
        2000,
        2500,
    );
    timing_sample.failure = Some("reset".to_owned());
    let hitch_diagnostic = hitch_detector
        .analyze(&timing_sample, now)
        .unwrap_or_else(|| panic!("diagnostic"));
    assert_eq!(hitch_diagnostic.kind, "manifest");
    assert_eq!(
        hitch_diagnostic.reasons,
        "manifest-http-404,manifest-reset,slow-manifest-headers,slow-manifest-total"
    );
    assert_eq!(hitch_diagnostic.stream_id, "-");

    let hitch_diagnostic = hitch_detector
        .analyze(
            &sample("GET", "/a/index.mpd", "https://h/p/x", 200, 2000, 10),
            now,
        )
        .unwrap_or_else(|| panic!("diagnostic"));
    assert_eq!(
        (hitch_diagnostic.kind, hitch_diagnostic.reasons.as_str()),
        ("manifest", "slow-manifest-headers")
    );

    let hitch_diagnostic = hitch_detector
        .analyze(&sample("GET", "/a/seg.ts", lazy, 200, 1600, 10), now)
        .unwrap_or_else(|| panic!("diagnostic"));
    assert_eq!(
        (
            hitch_diagnostic.kind,
            hitch_diagnostic.reasons.as_str(),
            hitch_diagnostic.stream_id.as_str(),
            hitch_diagnostic.segment,
            hitch_diagnostic.previous_segment,
            hitch_diagnostic.gap_ms
        ),
        ("segment", "slow-upstream-headers", "wk_s1", 10, -1, -1)
    );

    let skip = "https://us1.vrcresolver.com/api/proxy/lazy-hls/wk_s1/seg_000013.ts";
    let hitch_diagnostic = hitch_detector
        .analyze(
            &sample("GET", "/a/seg.ts", skip, 200, 10, 10),
            now + Duration::from_secs(3),
        )
        .unwrap_or_else(|| panic!("diagnostic"));
    assert_eq!(
        (
            hitch_diagnostic.reasons.as_str(),
            hitch_diagnostic.previous_segment,
            hitch_diagnostic.gap_ms,
            hitch_diagnostic.segment
        ),
        ("segment-skip", 10, 3000, 13)
    );

    let back = "https://us1.vrcresolver.com/api/proxy/lazy-hls/wk_s1/seg_000005.ts";
    let hitch_diagnostic = hitch_detector
        .analyze(
            &sample("GET", "/a/seg.ts", back, 200, 10, 10),
            now + Duration::from_secs(4),
        )
        .unwrap_or_else(|| panic!("diagnostic"));
    assert_eq!(
        (
            hitch_diagnostic.reasons.as_str(),
            hitch_diagnostic.previous_segment
        ),
        ("segment-backtrack", 13)
    );
}

#[test]
fn hitch_lazy_parse_golden() {
    for (url, expected) in [
        (
            "https://h/api/proxy/lazy-hls/wk_a/seg_000291.ts",
            Some(("wk_a", 291)),
        ),
        (
            "https://h/api/proxy/LAZY-HLS/wk_a/x/seg_7.ts?q=1",
            Some(("wk_a", 7)),
        ),
        ("https://h/api/proxy/lazy-hls/wk_a/index.m3u8", None),
        ("https://h/api/proxy/lazy-hls/seg_1.ts", None),
        ("relative/lazy-hls/wk_a/seg_1.ts", None),
        ("https://h/api/proxy/lazy-hls/wk_a/seg_.ts", None),
        ("https://h/api/proxy/lazy-hls/wk_a/seg_99999999999.ts", None),
    ] {
        let got = parse_lazy_segment(url);
        assert_eq!(
            got.as_ref().map(|(text, count)| (text.as_str(), *count)),
            expected,
            "{url}"
        );
    }
}

#[test]
fn hitch_flags_segment_retries_but_not_steady_pacing() {
    let hitch_detector = HitchDetector::new();
    let now = utc(1_778_454_000);
    let timing_sample = sample(
        "GET",
        "/play/a/seg_000042.ts",
        "https://us1.vrcresolver.com/api/proxy/lazy-hls/wk_abc/seg_000042.ts",
        206,
        20,
        40,
    );
    assert!(hitch_detector.analyze(&timing_sample, now).is_none());
    let retry = hitch_detector
        .analyze(&timing_sample, now + Duration::from_secs(2))
        .unwrap_or_else(|| panic!("retry"));
    assert!(retry.reasons.contains("segment-retry"));
    assert_eq!(retry.previous_segment, 42);
    assert!(
        hitch_detector
            .analyze(&timing_sample, now + Duration::from_secs(40))
            .is_none()
    );

    let hitch_detector = HitchDetector::new();
    let mut time = utc(1_790_706_412);
    for segment in 3..12 {
        let timing_sample = sample(
            "GET",
            &format!("/play/c629a1455fd0/seg_{segment:06}.ts"),
            &format!(
                "https://proxy.whyknot.dev/api/proxy/lazy-hls/wk_fe89cc94bd139c30p/seg_{segment:06}.ts"
            ),
            206,
            70,
            100,
        );
        assert!(
            hitch_detector.analyze(&timing_sample, time).is_none(),
            "segment {segment}"
        );
        time += Duration::from_millis(7200);
    }
}

#[test]
fn hitch_record_keeps_detail_in_files_with_either_development_setting() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let log = Log::to_file(&dir.path().join("relay.log"));
    let (console, output) = capture_console();
    let hitch_detector = HitchDetector::new();
    let mut timing_sample = sample(
        "GET",
        "/play/a/seg.ts",
        "https://us1.vrcresolver.com/api/proxy/lazy-hls/wk_abc/seg_000001.ts?playback_id=secret",
        502,
        10,
        3000,
    );
    timing_sample.lazy_generator = Some("ffmpeg".to_owned());
    timing_sample.lazy_wait_ms = 5;
    timing_sample.failure = Some("body_idle_timeout".to_owned());
    hitch_detector.record(&timing_sample, utc(1_790_769_600), &console, &log);
    log.close();
    let text = fs::read_to_string(dir.path().join("relay.log")).unwrap_or_default();
    assert!(text.contains(
        "[relay][hitch] reasons=segment-http-502,segment-body_idle_timeout,slow-segment-total kind=segment stream=wk_abc segment=1 status=502 lazy=HIT lazy_wait_ms=5 lazy_generator=ffmpeg header_ms=10 total_ms=3000 bytes=100 failure=body_idle_timeout target=us1.vrcresolver.com"
    ), "{text}");
    assert!(!text.contains("secret"));
    assert_eq!(output.text(), "");

    let log = Log::disabled();
    log.set_development_console(true);
    let (console, output) = capture_console();
    HitchDetector::new().record(&timing_sample, utc(1_790_769_600), &console, &log);
    assert_eq!(output.text(), "");
    assert!(output.logs().contains(
        "[hitch] reasons=segment-http-502,segment-body_idle_timeout,slow-segment-total kind=segment stream=wk_abc segment=1 status=502 lazy=HIT lazy_wait_ms=5 lazy_generator=ffmpeg header_ms=10 total_ms=3000 bytes=100 failure=body_idle_timeout"
    ), "{}", output.logs());
}

#[test]
fn hitch_record_names_the_cf_ray_only_when_the_origin_sent_one() {
    let log = Log::disabled();
    log.set_development_console(true);
    let mut slow = sample(
        "GET",
        "/play/a/seg.ts",
        "https://us1.vrcresolver.com/api/proxy/hls/seg_000001.ts?playback_id=secret",
        200,
        10,
        3000,
    );
    slow.cf_ray = Some("8f2c1b3a4d5e6f70-IAD".to_owned());
    let (console, output) = capture_console();
    HitchDetector::new().record(&slow, utc(1_790_769_600), &console, &log);
    assert!(
        output.logs().contains(
            "reasons=slow-segment-total kind=segment stream=- status=200 lazy=HIT header_ms=10 total_ms=3000 bytes=100 target=us1.vrcresolver.com req=fixture-request sent=200 cf_ray=8f2c1b3a4d5e6f70-IAD"
        ),
        "{}",
        output.logs()
    );
    assert!(!output.logs().contains("secret"));

    slow.cf_ray = None;
    let (console, output) = capture_console();
    HitchDetector::new().record(&slow, utc(1_790_769_600), &console, &log);
    assert!(
        output.logs().contains("req=fixture-request sent=200"),
        "{}",
        output.logs()
    );
    assert!(!output.logs().contains("cf_ray="), "{}", output.logs());

    slow.cf_ray = Some("bad ray?token=secret".to_owned());
    let (console, output) = capture_console();
    HitchDetector::new().record(&slow, utc(1_790_769_600), &console, &log);
    assert!(
        output.logs().contains("sent=200 cf_ray=unknown"),
        "{}",
        output.logs()
    );
    assert!(!output.logs().contains("secret"));
}
