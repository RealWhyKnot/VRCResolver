use super::*;

#[test]
fn offset_rescan_and_resolution_tables() {
    assert_eq!(initial_read_offset_for_new_file(1234, true), 1234);
    assert_eq!(initial_read_offset_for_new_file(1234, false), 0);
    for (has, since, expected) in [
        (false, 0, true),
        (false, 100, true),
        (true, 1000, false),
        (true, 4999, false),
        (true, 5000, true),
        (true, -1, true),
    ] {
        assert_eq!(
            should_rescan_directory(has, since),
            expected,
            "{has} {since}"
        );
    }
    let cases: &[(&str, Option<(i32, i32)>)] = &[
        (
            "[Always] [Video Playback] Switched to 1920x1080",
            Some((1920, 1080)),
        ),
        (
            "[AVProVideo] PostStateChanged: OpeningToPlaying fwidth=1280 fheight=720",
            Some((1280, 720)),
        ),
        (
            "[Video Playback] switched to resolution 640x360",
            Some((640, 360)),
        ),
        (
            "[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1280x720@0.00)",
            Some((1280, 720)),
        ),
        (
            "[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1920x1080@30.00)",
            Some((1920, 1080)),
        ),
        ("[AVProVideo] Using playback path: MF (0x0@0.00)", None),
        ("[AVProVideo] Using playback path: MF (1920x0@30.00)", None),
        ("[AVProVideo] Using playback path: MF (1280x720)", None),
        (
            "[OtherPlayer] Using playback path: MF (1280x720@30.00)",
            None,
        ),
        ("[Video Playback] Switched to 8x8", None),
        ("[Video Playback] Switched to 1920x9999", None),
        ("[Video Playback] Switched to 99999x1080", None),
        ("fwidth=1280 only", None),
        ("fheight=720 fwidth=1280", None),
        ("   ", None),
        ("Unswitched to 1920x1080", None),
        ("Switched to 1920x1080", None),
        ("[Display] Switched to 1920x1080", None),
        ("Window resolution Switched to 1920x1080", None),
        ("[Behaviour] Camera Switched to resolution 2560x1440", None),
        ("[AVProVideo] Switched to 854x480", Some((854, 480))),
    ];
    for (line, expected) in cases {
        assert_eq!(parse_observed_resolution(line), *expected, "{line}");
    }
}

#[test]
fn first_log_is_tailed_from_its_end_and_truncation_restarts() {
    let rig = Rig::new();
    let mut logs = LogDir::new(rig.dir.path());
    let mut log_monitor = rig.monitor();
    let log = logs.write("output_log_a.txt", &format!("{}\n", opening(PLAYBACK)));
    log_monitor.poll_once(rig.now());
    assert_eq!(log_monitor.last_opened_url(), None);
    let text = "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=b";
    fs::write(&log, format!("{}\n", opening(text))).unwrap_or_else(|error| panic!("{error}"));
    logs.touch(&log);
    rig.clock.advance(secs(1));
    log_monitor.poll_once(rig.now());
    assert_eq!(
        log_monitor.last_opened_url(),
        None,
        "a shrunk file resets without replaying"
    );
    fs::write(&log, "x\n").unwrap_or_else(|error| panic!("{error}"));
    logs.touch(&log);
    rig.clock.advance(secs(1));
    log_monitor.poll_once(rig.now());
    logs.append(&log, &format!("{}\n", opening(text)));
    rig.clock.advance(secs(1));
    log_monitor.poll_once(rig.now());
    assert_eq!(log_monitor.last_opened_url(), Some(text));
}

#[test]
fn half_written_line_stays_with_its_own_log() {
    let rig = Rig::new();
    let mut logs = LogDir::new(rig.dir.path());
    let mut log_monitor = rig.monitor();
    let (first_stream, second_stream) = (
        "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=a1",
        "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=b1",
    );
    let path = logs.write(
        "output_log_a.txt",
        "2026.10.11 10:00:00 Debug      -  boot\n",
    );
    rig.clock.advance(secs(10));
    log_monitor.poll_once(rig.now());
    logs.append(
        &path,
        "2026.10.11 10:00:05 Debug      -  [AVProVideo] Opening https://us1.vrcresolver.com/api/proxy/mani",
    );
    rig.clock.advance(secs(10));
    log_monitor.poll_once(rig.now());
    logs.write("output_log_b.txt", &format!("{}\n", opening(second_stream)));
    rig.clock.advance(secs(10));
    log_monitor.poll_once(rig.now());
    assert_eq!(log_monitor.last_opened_url(), Some(second_stream));
    logs.append(
        &path,
        "fest.m3u8?q=a1 (offset 0) with API MediaFoundation\n",
    );
    rig.clock.advance(secs(10));
    log_monitor.poll_once(rig.now());
    assert_eq!(log_monitor.last_opened_url(), Some(first_stream));
}

#[test]
fn initial_tail_processes_a_completed_setting_without_replaying_history() {
    let rig = Rig::new();
    let mut logs = LogDir::new(rig.dir.path());
    let mut monitor = rig.monitor();
    let log = logs.write(
        "output_log_a.txt",
        &format!("{}\r\nAllow untrusted URLs: Tr", opening(PLAYBACK)),
    );
    monitor.poll_once(rig.now());
    assert_eq!(monitor.last_opened_url(), None);

    let blocked = "[Video Playback] Error: AccessDenied\r\n";
    let hint = "Enable Allow Untrusted URLs in VRChat Settings > Comfort & Safety.";
    logs.append(&log, &format!("ue\r\n{blocked}"));
    monitor.poll_once(rig.now());
    assert!(!rig.output.text().contains(hint));
    assert_eq!(monitor.last_opened_url(), None);

    logs.append(&log, &format!("Allow untrusted URLs: False\r\n{blocked}"));
    monitor.poll_once(rig.now());
    assert_eq!(rig.output.text().matches(hint).count(), 1);
}

#[test]
fn missing_directory_and_non_log_files_are_ignored() {
    let rig = Rig::new();
    let mut log_monitor = rig.monitor();
    log_monitor.poll_once(rig.now());
    let mut logs = LogDir::new(rig.dir.path());
    logs.write("debug.txt", &format!("{}\n", opening(PLAYBACK)));
    logs.write("output_log_x.log", &format!("{}\n", opening(PLAYBACK)));
    fs::create_dir_all(logs.path.join("output_log_dir.txt"))
        .unwrap_or_else(|error| panic!("{error}"));
    rig.clock.advance(secs(10));
    log_monitor.poll_once(rig.now());
    let log = logs.write("OUTPUT_LOG_upper.TXT", "boot\n");
    rig.clock.advance(secs(10));
    log_monitor.poll_once(rig.now());
    logs.append(&log, &format!("{}\n", opening(PLAYBACK)));
    rig.clock.advance(secs(10));
    log_monitor.poll_once(rig.now());
    assert_eq!(log_monitor.last_opened_url(), Some(PLAYBACK));
}
