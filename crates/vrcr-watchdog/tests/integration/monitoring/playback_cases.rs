use super::*;

#[test]
fn native_resolution_points_to_repair_only_when_the_wrapper_was_missing() {
    let rig = Rig::new();
    let missing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let state = Arc::clone(&missing);
    let stats = Arc::new(Stats::new(rig.now()));
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
    dependencies.stats = Some(Arc::clone(&stats));
    dependencies.wrapper_missing = Some(Box::new(move || state.load(Ordering::Relaxed)));
    let mut monitor = rig.monitor_with(dependencies);
    let source = "https://youtube.com/watch?v=abc123XYZ09";
    let result = "https://media.example.test/video.mp4";
    let hint = "Type repair to reconnect VRCResolver to VRChat's video player.";
    let feed = |monitor: &mut VrcLogMonitor, source, result| {
        rig.feed(
            monitor,
            &format!("[Video Playback] URL '{source}' resolved to '{result}'\n"),
        );
    };
    feed(&mut monitor, source, result);
    assert!(!rig.out.text().contains(hint));

    missing.store(true, Ordering::Relaxed);
    feed(
        &mut monitor,
        source,
        "http://localhost.youtube.com:31415/play/2",
    );
    stats.playback.record_resolve_request(
        "https://www.youtube.com/watch?v=abc123XYZ09&si=example",
        rig.now(),
    );
    feed(&mut monitor, source, result);
    assert!(!rig.out.text().contains(hint));

    rig.clock.advance(Duration::from_secs(61));
    feed(&mut monitor, source, result);
    feed(
        &mut monitor,
        "https://source.example.test/watch?id=9",
        result,
    );
    assert_eq!(rig.out.text().matches(hint).count(), 1);

    missing.store(false, Ordering::Relaxed);
    monitor.poll_once(rig.now());
    missing.store(true, Ordering::Relaxed);
    rig.clock.advance(secs(61));
    feed(&mut monitor, source, result);
    assert_eq!(rig.out.text().matches(hint).count(), 2);
}

#[test]
fn alternating_logs_do_not_replay_old_lines() {
    let rig = Rig::new();
    let mut logs = LogDir::new(rig.dir.path());
    let sessions = Arc::new(AtomicU32::new(0));
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, None));
    let counter = std::sync::Arc::clone(&sessions);
    dependencies.on_new_session = Some(Box::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    let mut monitor = rig.monitor_with(dependencies);
    let (stream_a_first, stream_a_second, stream_b) = (
        "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=a1",
        "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=a2",
        "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=b1",
    );
    let step = |monitor: &mut VrcLogMonitor| {
        rig.clock.advance(secs(10));
        monitor.poll_once(rig.now());
    };
    let count = || sessions.load(Ordering::SeqCst);

    let log_a = logs.write(
        "output_log_a.txt",
        "2026.10.11 10:00:00 Debug      -  boot\n",
    );
    step(&mut monitor);
    assert_eq!(count(), 0);
    logs.append(&log_a, &format!("{}\n", opening(stream_a_first)));
    step(&mut monitor);
    assert_eq!(
        (monitor.last_opened_url(), count()),
        (Some(stream_a_first), 0)
    );
    let log_b = logs.write("output_log_b.txt", &format!("{}\n", opening(stream_b)));
    step(&mut monitor);
    assert_eq!((monitor.last_opened_url(), count()), (Some(stream_b), 1));
    logs.touch(&log_a);
    step(&mut monitor);
    assert_eq!((monitor.last_opened_url(), count()), (Some(stream_b), 1));
    logs.touch(&log_b);
    step(&mut monitor);
    assert_eq!((monitor.last_opened_url(), count()), (Some(stream_b), 1));
    logs.append(&log_a, &format!("{}\n", opening(stream_a_second)));
    step(&mut monitor);
    assert_eq!(
        (monitor.last_opened_url(), count()),
        (Some(stream_a_second), 1)
    );
    logs.touch(&log_b);
    step(&mut monitor);
    assert_eq!(
        (monitor.last_opened_url(), count()),
        (Some(stream_a_second), 1)
    );
}

#[test]
fn load_failure_arms_the_og_hint_before_evicting_the_cache() {
    let rig = Rig::new().with_cache();
    let mut monitor = rig.monitor();
    rig.store(PLAYBACK);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(ms(2500));
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    let hint = rig.hint.as_ref().unwrap_or_else(|| panic!("hint"));
    assert!(hint.should_prefer_og(SOURCE));
    assert!(!rig.cached(PLAYBACK));
    assert_eq!(
        rig.sink.all(),
        vec![(PLAYBACK.to_owned(), feedback::LOAD_FAILURE, 2500, None)]
    );
    let text = rig.out.logs();
    assert_eq!(
        rig.out.text(),
        format!(
            "  Failed     {:<28}VRChat couldn't load the video.\n",
            "us1.vrcresolver.com"
        )
    );
    assert!(text.contains("load_failure ms=2500 url="), "{text}");
    assert!(text.contains(" evicted=1 og_hint=armed"), "{text}");
    assert!(!monitor.stall_armed());
}

#[test]
fn a_late_load_failure_falls_back_to_the_open_that_never_started() {
    let rig = Rig::new().with_gate();
    let mut monitor = rig.monitor();
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(ms(35_001));
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    assert_eq!(
        rig.sink.all(),
        vec![(PLAYBACK.to_owned(), feedback::LOAD_FAILURE, 35_001, None)]
    );
    assert!(!monitor.stall_armed());
}

#[test]
fn mark_playback_failure_arms_the_og_hint_for_the_stall_path() {
    let rig = Rig::new().with_cache();
    let monitor = rig.monitor();
    rig.store(PLAYBACK);
    let recovery = monitor.mark_playback_failure(PLAYBACK);
    assert_eq!(recovery.evicted, 1);
    assert!(recovery.og_hint_armed);
    assert!(
        rig.hint
            .as_ref()
            .is_some_and(|hint| hint.should_prefer_og(SOURCE))
    );
    assert!(!rig.cached(PLAYBACK));
}

#[test]
fn leaving_the_world_mid_load_is_not_a_failed_play() {
    let rig = Rig::new().with_gate();
    let mut monitor = rig.monitor();
    monitor.mark_playback_failure("https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=a");
    monitor.mark_playback_failure("https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=b");
    rig.feed(
        &mut monitor,
        "2026.09.29 13:23:56 Debug      -  [AVProVideo] Opening https://us1.vrcresolver.com/api/proxy/manifest.mp4?q=c (offset 0) with API MediaFoundation\n\
         2026.09.29 13:23:59 Debug      -  [Behaviour] OnLeftRoom\n\
         2026.09.29 13:24:00 Error      -  [AVProVideo] Error: Loading failed.  File not found, codec not supported, video resolution too high or insufficient system resources.\n",
    );
    rig.tick(&mut monitor, secs(400));
    assert!(!rig.gate_open());
    assert_eq!(
        rig.sink.all(),
        <[(std::string::String, &str, i32, std::option::Option<i32>); 0]>::default()
    );
    assert!(monitor.next_deadline().is_none());
    assert!(
        rig.file_log()
            .contains("[vrclog] stopped watching us1.vrcresolver.com reason=world_change")
    );
}

#[test]
fn a_stalled_play_in_the_same_world_still_counts() {
    let rig = Rig::new().with_gate();
    let mut monitor = rig.monitor();
    monitor.mark_playback_failure("https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=a");
    monitor.mark_playback_failure("https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=b");
    rig.feed(
        &mut monitor,
        "2026.09.29 13:24:01 Debug      -  [Behaviour] Entering Room: Hazy Glow\n\
         2026.09.29 13:24:16 Debug      -  [AVProVideo] Opening https://us1.vrcresolver.com/api/proxy/manifest.mp4?q=c (offset 0) with API MediaFoundation\n",
    );
    assert_eq!(monitor.next_deadline(), Some(rig.now() + secs(300)));
    rig.tick(&mut monitor, secs(299));
    assert!(!rig.gate_open());
    rig.tick(&mut monitor, secs(1));
    assert!(rig.gate_open());
    assert_eq!(
        rig.sink.all(),
        vec![(
            "https://us1.vrcresolver.com/api/proxy/manifest.mp4?q=c".to_owned(),
            feedback::SILENT_STALL,
            300_000,
            None
        )]
    );
    assert_eq!(
        rig.out.text(),
        format!(
            "  Stalled    {:<28}The video stopped loading in VRChat.\n  Too many videos failed in a row. VRChat plays videos on its own until the server is back.\n",
            "us1.vrcresolver.com"
        )
    );
    assert!(rig.out.logs().contains("silent_stall ms=300000 url="));
}

#[test]
fn avpro_playback_dimensions_confirm_the_open_video_before_the_startup_deadline() {
    for rate in ["0.00", "30.00"] {
        let rig = Rig::new().with_cache().with_gate();
        rig.store(PLAYBACK);
        let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
        dependencies.silent_stall_window = vrclog::DEFAULT_SILENT_STALL_WINDOW;
        let mut monitor = rig.monitor_with(dependencies);
        rig.feed(&mut monitor, &format!("{}\n", opening(PLAYBACK)));
        rig.clock.advance(secs(5));
        rig.feed(
            &mut monitor,
            &format!(
                "2026.11.24 19:04:06 Debug - [AVProVideo] Using playback path: MF-MediaEngine-Hardware (1280x720@{rate})\n"
            ),
        );
        assert!(!monitor.stall_armed(), "{rate}");
        assert_eq!(
            monitor.observed_delivered_height(PLAYBACK, rig.now()),
            Some(720)
        );
        rig.tick(&mut monitor, secs(55));
        assert!(
            rig.sink
                .kinds()
                .iter()
                .all(|kind| *kind == feedback::PLAYING)
        );
        assert_eq!(
            rig.sink.all()[0],
            (PLAYBACK.to_owned(), feedback::PLAYING, 5000, Some(720))
        );
        assert!(rig.cached(PLAYBACK));
        assert!(!rig.gate_open());
    }
}

#[test]
fn startup_lines_without_media_leave_the_production_deadline_armed() {
    for line in [
        "Now Playing: something",
        "Load Url: x",
        "[AVProVideo] Using playback path: MF",
        "[AVProVideo] Using playback path: MF-MediaEngine-Hardware (0x0@0.00)",
    ] {
        let rig = Rig::new().with_cache();
        rig.store(PLAYBACK);
        let opened = trust_gateway::build(
            &FirstPartyPolicy::default(),
            51234,
            PLAYBACK,
            Some("no-contact"),
            "http",
        )
        .expect("gateway URL");
        let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
        dependencies.silent_stall_window = vrclog::DEFAULT_SILENT_STALL_WINDOW;
        let mut monitor = rig.monitor_with(dependencies);
        rig.feed(
            &mut monitor,
            &format!("[AVProVideo] Opening {opened}\n{line}\n"),
        );
        assert_eq!(
            monitor.next_deadline(),
            Some(rig.now() + secs(12)),
            "{line}"
        );
        rig.tick(&mut monitor, ms(11_999));
        assert!(rig.sink.all().is_empty(), "{line}");
        rig.tick(&mut monitor, ms(1));
        assert_eq!(rig.sink.kinds(), [feedback::SILENT_STALL], "{line}");
        assert!(!rig.cached(PLAYBACK));
    }
}

#[test]
fn decoded_resolution_disarms_only_the_current_play_deadline() {
    let rig = Rig::new();
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
    dependencies.silent_stall_window = vrclog::DEFAULT_SILENT_STALL_WINDOW;
    let mut monitor = rig.monitor_with(dependencies);
    rig.feed(&mut monitor, &format!("{}\n", opening(PLAYBACK)));
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    rig.tick(&mut monitor, secs(10));
    assert_eq!(rig.sink.kinds(), [feedback::PLAYING]);
    let other = "https://us1.vrcresolver.com/api/proxy/other.mp4?q=other";
    rig.feed(&mut monitor, &format!("{}\n", opening(other)));
    rig.tick(&mut monitor, secs(12));
    assert_eq!(
        rig.sink.all()[1],
        (other.to_owned(), feedback::SILENT_STALL, 12_000, None)
    );
}

#[test]
fn playing_feedback_repeats_while_the_height_is_fresh() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    assert_eq!(monitor.playing_feedback_url(), Some(PLAYBACK));
    rig.tick(&mut monitor, secs(14));
    assert_eq!(rig.sink.kinds().len(), 1);
    rig.tick(&mut monitor, secs(1));
    rig.tick(&mut monitor, secs(15));
    let all = rig.sink.all();
    assert_eq!(all.len(), 3);
    assert_eq!(
        all[1],
        (PLAYBACK.to_owned(), feedback::PLAYING, 17_000, Some(720))
    );
    assert_eq!(all[2].2, 32_000);

    rig.feed(
        &mut monitor,
        "[AVProVideo] Opening https://cdn.example.com/other.mp4\n",
    );
    assert_eq!(monitor.playing_feedback_url(), None);
    rig.feed(&mut monitor, "Now Playing: other\n");
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    assert_eq!(
        monitor.playing_feedback_url(),
        None,
        "a new opening requires its own decode evidence"
    );
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    rig.tick(&mut monitor, vrclog::DELIVERED_HEIGHT_TTL + secs(1));
    assert_eq!(
        monitor.playing_feedback_url(),
        None,
        "an expired height ends the loop"
    );
    let before = rig.sink.all().len();
    rig.tick(&mut monitor, secs(60));
    assert_eq!(rig.sink.all().len(), before);
}

#[test]
fn a_wedged_relay_is_handed_to_the_bypass_instead_of_counting() {
    for handled in [true, false] {
        let rig = Rig::new().with_gate();
        let activity = Arc::new(RelayActivity::new());
        let ports = Arc::new(Mutex::new(Vec::new()));
        let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, None));
        dependencies.silent_stall_window = vrclog::DEFAULT_SILENT_STALL_WINDOW;
        let seen = std::sync::Arc::clone(&ports);
        dependencies.relay_wedge = Some(RelayWedge {
            activity: std::sync::Arc::clone(&activity),
            on_wedged: Box::new(move |position| {
                seen.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(position);
                handled
            }),
        });
        let mut monitor = rig.monitor_with(dependencies);
        let local =
            format!("http://localhost.youtube.com:51234/play/p{handled}/manifest.m3u8?target=x");
        monitor.mark_playback_failure(PLAYBACK);
        monitor.mark_playback_failure(PLAYBACK);
        rig.feed(&mut monitor, &format!("[AVProVideo] Opening {local}\n"));
        rig.tick(&mut monitor, secs(12));
        assert_eq!(
            *ports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![51234]
        );
        let text = rig.out.logs();
        assert!(text.contains(
            "relay_pool_wedged ms=12000 port=51234: VRChat never reached the local relay"
        ));
        assert_eq!(text.contains("; counting as a failed play"), !handled);
        rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
        assert_eq!(
            rig.sink.kinds(),
            if handled {
                vec![]
            } else {
                vec![feedback::SILENT_STALL]
            }
        );

        activity.record(&format!("/play/p{handled}/seg1.ts"));
        assert!(!monitor.handle_wedged_relay(&local, 1));
    }
}

#[test]
fn load_failures_are_only_blamed_when_sound_output_works() {
    for (no_devices, state, blamed) in [
        (true, AudioState::InUse, false),
        (true, AudioState::NoDevice, false),
        (true, AudioState::Ok, true),
        (true, AudioState::Unknown, true),
        (false, AudioState::InUse, true),
    ] {
        let rig = Rig::new().with_cache().with_gate();
        let mut monitor = rig.monitor_with(rig.dependencies(AudioCheck::new(
            state,
            Some("Speakers (3- fifine Microphone)"),
        )));
        if no_devices {
            rig.feed(
                &mut monitor,
                "uSpeak: SetInputDevice 0 (0 total, index out of range) 'No device available'\n",
            );
        }
        rig.store(PLAYBACK);
        for count in 0..health::OPEN_THRESHOLD {
            let playback = if count == 0 {
                PLAYBACK.to_owned()
            } else {
                format!("{PLAYBACK}{count}")
            };
            rig.feed(
                &mut monitor,
                &format!("[AVProVideo] Opening {playback}\n[AVProVideo] Error: Loading failed\n"),
            );
        }
        let label = format!("{no_devices} {state:?}");
        assert_eq!(rig.gate_open(), blamed, "{label}");
        assert_eq!(
            rig.hint
                .as_ref()
                .is_some_and(|hint| hint.should_prefer_og(SOURCE)),
            blamed,
            "{label}"
        );
        assert_eq!(rig.cached(PLAYBACK), !blamed, "{label}");
        let probes = if no_devices {
            1 + health::OPEN_THRESHOLD
        } else {
            0
        };
        assert_eq!(rig.probes.load(Ordering::SeqCst), probes, "{label}");
        let text = rig.out.logs();
        if !blamed {
            assert!(text.contains("VRChat has no sound output: "), "{text}");
            assert!(
                text.contains("video failed to load because VRChat has no sound output: "),
                "{text}"
            );
            assert!(text.contains("(not a resolver fault)"));
            assert_eq!(
                rig.sink.all(),
                <[(std::string::String, &str, i32, std::option::Option<i32>); 0]>::default()
            );
            assert!(rig.file_log().contains(&format!(
                "load_failure_no_sound_output ms=0 state={}",
                state.name()
            )));
        }
    }
}

#[tokio::test]
async fn the_driver_tails_a_real_log_and_fires_the_stall_timer() {
    let rig = Rig::new();
    let mut logs = LogDir::new(rig.dir.path());
    let log = logs.write("output_log_a.txt", "boot\n");
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, None));
    dependencies.silent_stall_window = ms(300);
    let monitor = rig.monitor_with(dependencies);
    let cancel = CancellationToken::new();
    let task = monitor.spawn(vrcr_watchdog::clock::system(), cancel.clone());
    tokio::time::sleep(ms(200)).await;
    logs.append(&log, &format!("{}\n", opening(PLAYBACK)));
    let deadline = tokio::time::Instant::now() + secs(5);
    while rig.sink.all().is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(ms(25)).await;
    }
    let all = rig.sink.all();
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].0.as_str(), all[0].1),
        (PLAYBACK, feedback::SILENT_STALL)
    );
    assert!((300..1500).contains(&all[0].2), "{}", all[0].2);
    cancel.cancel();
    assert!(tokio::time::timeout(secs(2), task).await.is_ok());
}

#[test]
fn session_line_sums_the_whole_run() {
    let activity = Activity {
        resolves_total: 12,
        resolves_via_lh_yt: 2,
        resolves_cache_hits: 3,
        reconnects: 1,
        relay_requests: 4000,
        relay_bytes: 900 * 1024 * 1024,
        upstream_relay_bytes: 512 * 1024 * 1024,
        ..Activity::default()
    };
    let usage = ProcessUsage {
        cpu_100ns: 1_234_000_000,
        working_set: 50 * 1024 * 1024,
        peak_working_set: 150 * 1024 * 1024,
        private_bytes: 45 * 1024 * 1024,
        handles: 320,
    };
    assert_eq!(
        performance::session_line(secs(2 * 3600 + 13 * 60), &activity, Some(&usage)),
        "[session] up=2h13m resolves=12 cached=3 local_video=2 relay_req=4000 relay_mib=900.0 upstream_mib=512.0 reconnects=1 cpu_s=123.4 peak_ws_mib=150.0 ws_mib=50.0 private_mib=45.0 handles=320"
    );
    assert_eq!(
        performance::session_line(secs(30), &Activity::default(), None),
        "[session] up=0m resolves=0 cached=0 local_video=0 relay_req=0 relay_mib=0.0 upstream_mib=0.0 reconnects=0"
    );
}

fn open_and_fail(rig: &Rig, monitor: &mut VrcLogMonitor, url: &str) {
    rig.feed(monitor, &format!("[AVProVideo] Opening {url}\n"));
    rig.feed(monitor, "[AVProVideo] Error: Loading failed\n");
}

#[test]
fn a_world_reopening_a_dead_link_reports_it_once_per_ten_seconds() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    for _ in 0..25 {
        open_and_fail(&rig, &mut monitor, PLAYBACK);
    }
    assert_eq!(rig.sink.kinds(), [feedback::LOAD_FAILURE]);
    assert_eq!(rig.out.logs().matches("load_failure ms=").count(), 25);

    rig.clock.advance(secs(9));
    open_and_fail(&rig, &mut monitor, PLAYBACK);
    assert_eq!(rig.sink.kinds(), [feedback::LOAD_FAILURE]);

    rig.clock.advance(secs(1));
    open_and_fail(&rig, &mut monitor, PLAYBACK);
    assert_eq!(rig.sink.kinds(), [feedback::LOAD_FAILURE; 2]);
}

#[test]
fn a_failure_on_another_link_is_still_reported() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    open_and_fail(&rig, &mut monitor, PLAYBACK);
    open_and_fail(
        &rig,
        &mut monitor,
        "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=other",
    );
    assert_eq!(rig.sink.kinds(), [feedback::LOAD_FAILURE; 2]);
}

#[test]
fn a_world_cycling_through_many_dead_links_reports_each_once() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    let links: Vec<String> = (0..100)
        .map(|count| format!("https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=dead{count}"))
        .collect();
    for link in &links {
        open_and_fail(&rig, &mut monitor, link);
    }
    assert_eq!(rig.sink.kinds().len(), 100);

    open_and_fail(&rig, &mut monitor, &links[99]);
    open_and_fail(&rig, &mut monitor, &links[99]);
    assert_eq!(rig.sink.kinds().len(), 100);
}
