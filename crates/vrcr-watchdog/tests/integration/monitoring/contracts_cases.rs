use super::*;

#[test]
fn resolution_is_stored_for_the_current_url_and_confirms() {
    let rig = Rig::new().with_gate();
    let mut log_monitor = rig.monitor();
    rig.feed(
        &mut log_monitor,
        &format!("[AVProVideo] Opening {PLAYBACK}\n"),
    );
    rig.clock.advance(ms(1500));
    rig.feed(
        &mut log_monitor,
        "[Always] [Video Playback] Switched to 1920x1080\n",
    );
    assert_eq!(
        log_monitor.observed_delivered_height(PLAYBACK, rig.now()),
        Some(1080)
    );
    assert_eq!(
        rig.sink.all(),
        vec![(PLAYBACK.to_owned(), feedback::PLAYING, 1500, Some(1080))]
    );
}

#[test]
fn display_resolution_switches_do_not_change_the_delivered_height() {
    let rig = Rig::new();
    let mut log_monitor = rig.monitor();
    rig.feed(
        &mut log_monitor,
        &format!("[AVProVideo] Opening {PLAYBACK}\n"),
    );
    rig.clock.advance(ms(800));
    rig.feed(&mut log_monitor, "fwidth=640 fheight=360\n");
    rig.clock.advance(ms(400));
    rig.feed(
        &mut log_monitor,
        "Switched to 1920x1080\n[Display] Switched to resolution 2560x1440\n",
    );
    assert_eq!(
        log_monitor.observed_delivered_height(PLAYBACK, rig.now()),
        Some(360)
    );
    assert_eq!(
        rig.sink.all(),
        vec![(PLAYBACK.to_owned(), feedback::PLAYING, 800, Some(360))]
    );
    rig.clock.advance(ms(400));
    rig.feed(
        &mut log_monitor,
        "[Video Playback] Switched to resolution 1280x720\n",
    );
    assert_eq!(
        log_monitor.observed_delivered_height(PLAYBACK, rig.now()),
        Some(720)
    );
}

#[test]
fn another_players_playback_path_does_not_change_the_delivered_height() {
    let rig = Rig::new();
    let mut log_monitor = rig.monitor();
    rig.feed(
        &mut log_monitor,
        &format!("[AVProVideo] Opening {PLAYBACK}\n"),
    );
    rig.clock.advance(ms(600));
    rig.feed(
        &mut log_monitor,
        "[AVProVideo] Using playback path: MF-MediaEngine-Hardware (640x360@30.00)\n",
    );
    rig.clock.advance(ms(400));
    rig.feed(
        &mut log_monitor,
        "[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1920x1080@0.00)\n",
    );
    assert_eq!(
        log_monitor.observed_delivered_height(PLAYBACK, rig.now()),
        Some(360)
    );
    assert_eq!(
        rig.sink.all(),
        vec![(PLAYBACK.to_owned(), feedback::PLAYING, 600, Some(360))]
    );
    rig.clock.advance(ms(400));
    rig.feed(
        &mut log_monitor,
        &format!(
            "[AVProVideo] Opening {PLAYBACK}\n[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1920x1080@30.00)\n"
        ),
    );
    assert_eq!(
        log_monitor.observed_delivered_height(PLAYBACK, rig.now()),
        Some(1080)
    );
}

#[test]
fn partial_lines_wait_for_the_rest() {
    let rig = Rig::new();
    let mut log_monitor = rig.monitor();
    let first = "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=first";
    let second = "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=second";
    rig.feed(
        &mut log_monitor,
        &format!(
            "{}\n2026.10.11 10:00:05 Debug      -  [AVProVideo] Opening https://us1.vrcresolver.com/api/proxy/mani",
            opening(first)
        ),
    );
    assert_eq!(log_monitor.last_opened_url(), Some(first));
    rig.feed(
        &mut log_monitor,
        "fest.m3u8?q=second (offset 0) with API MediaFoundation\r\n",
    );
    assert_eq!(log_monitor.last_opened_url(), Some(second));
}

#[test]
fn a_multibyte_character_split_across_reads_survives() {
    let rig = Rig::new();
    let mut log_monitor = rig.monitor();
    let line = format!("[AVProVideo] Opening {PLAYBACK}&t=\u{00e9}\n");
    let bytes = line.as_bytes();
    let cut = bytes.len() - 2;
    log_monitor.process_bytes(&bytes[..cut], rig.now());
    assert_eq!(log_monitor.last_opened_url(), None);
    log_monitor.process_bytes(&bytes[cut..], rig.now());
    assert_eq!(
        log_monitor.last_opened_url(),
        Some(format!("{PLAYBACK}&t=\u{00e9}").as_str())
    );
}

#[test]
fn poll_waits_for_a_line_the_game_is_still_writing() {
    let rig = Rig::new();
    let mut logs = LogDir::new(rig.dir.path());
    let mut log_monitor = rig.monitor();
    let url = "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=a";
    let log = logs.write(
        "output_log_a.txt",
        "2026.10.11 10:00:00 Debug      -  boot\n",
    );
    rig.clock.advance(secs(10));
    log_monitor.poll_once(rig.now());
    logs.append(
        &log,
        "2026.10.11 10:00:05 Debug      -  [AVProVideo] Opening https://us1.vrcresolver.com/api/proxy/mani",
    );
    rig.clock.advance(secs(10));
    log_monitor.poll_once(rig.now());
    assert_eq!(log_monitor.last_opened_url(), None);
    logs.append(&log, "fest.m3u8?q=a (offset 0) with API MediaFoundation\n");
    rig.clock.advance(secs(10));
    log_monitor.poll_once(rig.now());
    assert_eq!(log_monitor.last_opened_url(), Some(url));
}

#[test]
fn repeated_failures_on_our_urls_open_the_gate() {
    let rig = Rig::new().with_gate();
    let log_monitor = rig.monitor();
    log_monitor.mark_playback_failure("https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=a");
    log_monitor.mark_playback_failure("https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=b");
    assert!(!rig.gate_open());
    log_monitor.mark_playback_failure("https://node1.whyknot.dev/api/proxy/manifest.m3u8?q=c");
    assert!(rig.gate_open());
    assert!(rig.output.logs().contains(
        "resolver paused -- 3 different videos failed to play; VRChat's own resolver takes over while things recover"
    ));

    let rig = Rig::new().with_gate();
    let log_monitor = rig.monitor();
    for value in ["a", "b", "c"] {
        log_monitor.mark_playback_failure(&format!("https://cdn.example.com/video-{value}.mp4"));
    }
    assert!(!rig.gate_open());
}

#[test]
fn observed_resolution_resets_the_streak_but_engine_selection_does_not() {
    for (line, opens_gate) in [
        ("[AVProVideo] Using playback path: MediaFoundation\n", true),
        (
            "[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1280x720@0.00)\n",
            false,
        ),
        ("[Always] [Video Playback] Switched to 1920x1080\n", false),
    ] {
        let rig = Rig::new().with_gate();
        let mut log_monitor = rig.monitor();
        log_monitor.mark_playback_failure(&format!("{PLAYBACK}1"));
        log_monitor.mark_playback_failure(&format!("{PLAYBACK}2"));
        rig.feed(
            &mut log_monitor,
            &format!("[AVProVideo] Opening {PLAYBACK}\n{line}"),
        );
        log_monitor.mark_playback_failure(&format!("{PLAYBACK}3"));
        log_monitor.mark_playback_failure(&format!("{PLAYBACK}4"));
        assert_eq!(rig.gate_open(), opens_gate, "{line}");
    }
}

#[test]
fn failure_feedback_carries_the_delivered_height() {
    let rig = Rig::new();
    let mut log_monitor = rig.monitor();
    rig.feed(
        &mut log_monitor,
        &format!("[AVProVideo] Opening {PLAYBACK}\n[Video Playback] Switched to 1920x1080\n"),
    );
    rig.feed(
        &mut log_monitor,
        &format!("[AVProVideo] Opening {PLAYBACK}\n[AVProVideo] Error: Loading failed\n"),
    );
    let all = rig.sink.all();
    assert_eq!(
        all.last().map(|file| (file.1, file.3)),
        Some((feedback::LOAD_FAILURE, Some(1080)))
    );
}

#[test]
fn trust_gateway_urls_are_reported_by_their_target() {
    let rig = Rig::new().with_gate();
    let mut log_monitor = rig.monitor();
    let policy = FirstPartyPolicy::default();
    let local =
        trust_gateway::build(&policy, 51234, PLAYBACK, Some("s1"), "http").unwrap_or_default();
    assert!(local.starts_with("http://localhost.youtube.com:51234/play/s1/manifest"));
    assert_eq!(log_monitor.canonical(&local), PLAYBACK);
    assert_eq!(
        log_monitor.canonical("https://cdn.example.com/a.mp4"),
        "https://cdn.example.com/a.mp4"
    );
    rig.feed(
        &mut log_monitor,
        &format!("[AVProVideo] Opening {local}\n[AVProVideo] Error: Loading failed\n"),
    );
    assert_eq!(rig.sink.all()[0].0, PLAYBACK);
}

#[test]
fn delivered_heights_are_capped() {
    let rig = Rig::new();
    let mut log_monitor = rig.monitor();
    for index in 0..70 {
        rig.clock.advance(ms(10));
        rig.feed(
            &mut log_monitor,
            &format!("[AVProVideo] Opening https://us1.vrcresolver.com/api/proxy/v.m3u8?q={index}\n[Video Playback] Switched to 640x360\n"),
        );
    }
    let now = rig.now();
    let kept = (0..70)
        .filter(|index| {
            log_monitor
                .observed_delivered_height(
                    &format!("https://us1.vrcresolver.com/api/proxy/v.m3u8?q={index}"),
                    now,
                )
                .is_some()
        })
        .count();
    assert_eq!(kept, vrclog::MAX_DELIVERED_HEIGHT_ENTRIES);
    assert!(
        log_monitor
            .observed_delivered_height("https://us1.vrcresolver.com/api/proxy/v.m3u8?q=0", now)
            .is_none()
    );
    assert!(
        log_monitor
            .observed_delivered_height("https://us1.vrcresolver.com/api/proxy/v.m3u8?q=69", now)
            .is_some()
    );
}

#[test]
fn system_line_lists_hardware_and_settings() {
    let information = SystemInformation {
        cpu: Some("AMD Ryzen 9 7950X 16-Core Processor".to_owned()),
        cores: 32,
        memory: Some(MemoryStatus {
            total: 64 * 1024 * 1024 * 1024,
            available: 20 * 1024 * 1024 * 1024 + 300 * 1024 * 1024,
        }),
        disk_free: Some(120 * 1024 * 1024 * 1024),
        settings: r#"{"playback":{"high_quality":false}}"#.to_owned(),
    };
    assert_eq!(
        performance::system_line(&information),
        r#"[startup] system cpu="AMD Ryzen 9 7950X 16-Core Processor" cores=32 ram_gib=64.0 ram_free_gib=20.3 disk_free_gib=120.0 settings={"playback":{"high_quality":false}}"#
    );
    let bare = SystemInformation {
        cores: 1,
        settings: "{}".to_owned(),
        ..SystemInformation::default()
    };
    assert_eq!(
        performance::system_line(&bare),
        "[startup] system cores=1 settings={}"
    );
    assert!(performance::logical_cores() >= 1);
}

#[test]
fn startup_phases_name_each_step_and_the_total() {
    let mut phases = Phases::start();
    phases.mark("settings");
    std::thread::sleep(Duration::from_millis(5));
    phases.mark("relay");
    assert_eq!(phases.names(), vec!["settings", "relay"]);
    let line = phases.line();
    assert!(line.starts_with("[startup] phases settings="), "{line}");
    assert!(line.contains("ms relay="), "{line}");
    let total: u128 = line
        .rsplit("total=")
        .next()
        .and_then(|text| text.strip_suffix("ms"))
        .and_then(|text| text.parse().ok())
        .unwrap_or_else(|| panic!("{line}"));
    assert!(total >= 5, "{line}");
}

#[cfg(windows)]
#[test]
fn process_usage_reads_this_process() {
    let process_usage = vrcr_shared::windows::process_usage().unwrap_or_else(|| panic!("no usage"));
    assert!(
        process_usage.working_set > 0
            && process_usage.peak_working_set >= process_usage.working_set
    );
    assert!(process_usage.private_bytes > 0 && process_usage.handles > 0);
    let memory_status =
        vrcr_shared::windows::memory_status().unwrap_or_else(|| panic!("no memory status"));
    assert!(memory_status.total > 0 && memory_status.available <= memory_status.total);
    assert!(
        vrcr_shared::windows::cpu_name()
            .is_some_and(|name| !name.is_empty() && !name.contains('\0'))
    );
}
