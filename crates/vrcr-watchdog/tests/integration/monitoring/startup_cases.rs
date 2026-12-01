use super::*;

const LOCAL: &str = "http://localhost.youtube.com:51234/play/current/index.m3u8";

fn monitor(rig: &Rig, activity: &Arc<RelayActivity>) -> VrcLogMonitor {
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, None));
    dependencies.silent_stall_window = vrclog::DEFAULT_SILENT_STALL_WINDOW;
    dependencies.relay_wedge = Some(RelayWedge {
        activity: Arc::clone(activity),
        on_wedged: Box::new(|_| false),
    });
    rig.monitor_with(dependencies)
}

#[test]
fn relay_ingress_allows_a_slow_decode_but_never_confirms_playback() {
    let rig = Rig::new();
    let activity = Arc::new(RelayActivity::new());
    let mut monitor = monitor(&rig, &activity);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {LOCAL}\n"));
    rig.clock.advance(secs(11));
    activity.record_get("/play/current/index.m3u8", rig.now());
    rig.tick(&mut monitor, secs(1));
    assert_eq!(rig.sink.all(), Vec::new());
    assert!(monitor.stall_armed());
    rig.tick(&mut monitor, secs(6));
    rig.feed(
        &mut monitor,
        "[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1280x720@0.00)\n",
    );
    assert_eq!(rig.sink.kinds(), [feedback::PLAYING]);
    assert!(!monitor.stall_armed());
}

#[test]
fn progress_cannot_extend_startup_past_thirty_seconds() {
    let rig = Rig::new();
    let activity = Arc::new(RelayActivity::new());
    let mut monitor = monitor(&rig, &activity);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {LOCAL}\n"));
    for _ in 0..29 {
        rig.clock.advance(secs(1));
        activity.record_get("/play/current/seg.ts", rig.now());
        monitor.fire_due(rig.now());
        assert_eq!(rig.sink.all(), Vec::new());
    }
    rig.tick(&mut monitor, secs(1));
    assert_eq!(rig.sink.kinds(), [feedback::SILENT_STALL]);
    assert!(!monitor.stall_armed());
}

#[test]
fn head_other_plays_and_old_gets_do_not_extend_the_fast_deadline() {
    for kind in ["head", "other", "old"] {
        let rig = Rig::new();
        let activity = Arc::new(RelayActivity::new());
        if kind == "old" {
            activity.record_get("/play/current/seg.ts", rig.now());
            rig.clock.advance(secs(5));
        }
        let mut monitor = monitor(&rig, &activity);
        rig.feed(&mut monitor, &format!("[AVProVideo] Opening {LOCAL}\n"));
        rig.clock.advance(secs(11));
        if kind == "head" {
            activity.record("/play/current/index.m3u8");
        } else if kind == "other" {
            activity.record_get("/play/other/seg.ts", rig.now());
        }
        rig.tick(&mut monitor, secs(1));
        assert_eq!(rig.sink.kinds(), [feedback::SILENT_STALL], "{kind}");
    }
}

#[test]
fn direct_live_playback_has_bounded_time_to_decode() {
    for url in [
        "rtsp://media.example/live",
        "rtspt://media.example/live",
        "https://media.example/live.m3u8",
        PLAYBACK,
    ] {
        for decoded in [true, false] {
            let rig = Rig::new();
            let mut monitor = monitor(&rig, &Arc::new(RelayActivity::new()));
            rig.feed(&mut monitor, &format!("[AVProVideo] Opening {url}\n"));
            rig.tick(&mut monitor, secs(18));
            assert!(rig.sink.all().is_empty(), "{url}");
            if decoded {
                rig.feed(
                    &mut monitor,
                    "[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1920x1080@30.00)\n",
                );
            }
            rig.tick(&mut monitor, secs(12));
            assert_eq!(
                rig.sink.kinds()[0],
                if decoded {
                    feedback::PLAYING
                } else {
                    feedback::SILENT_STALL
                }
            );
        }
    }
}

#[test]
fn file_polling_keeps_early_get_progress_but_rejects_stale_progress() {
    for stale in [false, true] {
        let rig = Rig::new();
        let activity = Arc::new(RelayActivity::new());
        let mut monitor = monitor(&rig, &activity);
        let directory = rig.dir.path().join("VRChat");
        fs::create_dir_all(&directory).expect("log directory");
        let log = directory.join("output_log_fixture.txt");
        fs::write(&log, "").expect("empty log");
        monitor.poll_once(rig.now());
        if stale {
            activity.record_get("/play/current/index.m3u8", rig.now());
            rig.clock.advance(secs(5));
        }
        fs::write(&log, format!("[AVProVideo] Opening {LOCAL}\n")).expect("opening log");
        rig.clock.advance(ms(200));
        if !stale {
            activity.record_get("/play/current/index.m3u8", rig.now());
        }
        rig.clock.advance(ms(800));
        monitor.poll_once(rig.now());
        assert!(monitor.stall_armed());
        rig.tick(&mut monitor, secs(12));
        if stale {
            assert_eq!(rig.sink.kinds(), [feedback::SILENT_STALL]);
        } else {
            assert_eq!(rig.sink.all(), Vec::new());
            rig.clock.advance(secs(5));
            use std::io::Write;
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(log)
                .expect("log append");
            writeln!(
                file,
                "[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1280x720@0.00)"
            )
            .expect("decode log");
            drop(file);
            monitor.poll_once(rig.now());
            assert_eq!(rig.sink.kinds(), [feedback::PLAYING]);
        }
    }
}

#[test]
fn an_old_gateway_session_error_cannot_fail_its_replacement_for_the_same_media() {
    let rig = Rig::new().with_cache();
    let mut monitor = rig.monitor();
    let wrap = |session| {
        trust_gateway::build(
            &FirstPartyPolicy::default(),
            51234,
            PLAYBACK,
            Some(session),
            "http",
        )
        .expect("gateway URL")
    };
    let older = wrap("older");
    let current = wrap("current");
    rig.store(PLAYBACK);
    rig.feed(
        &mut monitor,
        &format!("[AVProVideo] Opening {older}\n[AVProVideo] Opening {current}\n"),
    );
    let deadline = monitor.next_deadline();
    rig.feed(
        &mut monitor,
        &format!("[VideoTXL] Video error event: PlayerError {older}\n"),
    );
    assert_eq!(rig.sink.all(), Vec::new());
    assert_eq!(monitor.next_deadline(), deadline);
    assert!(rig.cached(PLAYBACK));
    rig.feed(
        &mut monitor,
        &format!("[VideoTXL] Video error event: PlayerError {current}\n"),
    );
    assert_eq!(rig.sink.kinds(), [feedback::LOAD_FAILURE]);
}

#[test]
fn explicit_failure_during_startup_grace_is_immediate() {
    let rig = Rig::new();
    let activity = Arc::new(RelayActivity::new());
    let mut monitor = monitor(&rig, &activity);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {LOCAL}\n"));
    rig.clock.advance(secs(11));
    activity.record_get("/play/current/index.m3u8", rig.now());
    rig.tick(&mut monitor, secs(1));
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    assert_eq!(rig.sink.kinds(), [feedback::LOAD_FAILURE]);
    assert!(!monitor.stall_armed());
}

#[test]
fn an_older_candidate_error_cannot_fail_a_new_candidate_for_the_same_source() {
    use vrcr_watchdog::emitted::{EmittedUrls, Origin};
    const OLDER: &str = "https://us1.vrcresolver.com/api/proxy/video.mp4?q=older";
    for wrapped in [true, false] {
        let rig = Rig::new().with_cache();
        let emitted = Arc::new(EmittedUrls::new(rig.clock.now()));
        for (url, id) in [(OLDER, "old"), (PLAYBACK, "current")] {
            emitted.remember(
                url,
                &Origin {
                    source_url: SOURCE.to_owned(),
                    correlation_id: Some(id.to_owned()),
                },
            );
        }
        let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, None));
        dependencies.emitted = Some(emitted);
        let mut monitor = rig.monitor_with(dependencies);
        rig.store(PLAYBACK);
        rig.feed(
            &mut monitor,
            &format!("[AVProVideo] Opening {OLDER}\n[AVProVideo] Opening {PLAYBACK}\n"),
        );
        let deadline = monitor.next_deadline();
        let observed = if wrapped {
            trust_gateway::build(
                &FirstPartyPolicy::default(),
                51234,
                OLDER,
                Some("old"),
                "http",
            )
            .expect("wrapped candidate")
        } else {
            OLDER.to_owned()
        };
        rig.feed(
            &mut monitor,
            &format!("[VideoTXL] Video error event: PlayerError {observed}\n"),
        );
        assert_eq!(rig.sink.all(), Vec::new());
        assert_eq!(monitor.next_deadline(), deadline);
        assert!(rig.cached(PLAYBACK));
        rig.feed(
            &mut monitor,
            &format!("[VideoTXL] Video error event: PlayerError {SOURCE}\n"),
        );
        assert_eq!(rig.sink.kinds(), [feedback::LOAD_FAILURE]);
        assert_eq!(
            rig.sink.0.lock().expect("feedback")[0]
                .correlation_id
                .as_deref(),
            Some("current")
        );
    }
}
