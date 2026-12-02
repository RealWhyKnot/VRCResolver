use vrcr_watchdog::diagnostics::{FailureContext, PlaybackSignals, apply_signals, relay_stage};

use super::*;

const LOCAL: &str = "http://localhost.youtube.com:51234/play/current/index.m3u8";

fn last(rig: &Rig) -> Feedback {
    rig.sink
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .last()
        .cloned()
        .expect("feedback")
}

fn relay_monitor(rig: &Rig, activity: &Arc<RelayActivity>, handled: bool) -> VrcLogMonitor {
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, None));
    dependencies.silent_stall_window = vrclog::DEFAULT_SILENT_STALL_WINDOW;
    dependencies.relay_wedge = Some(RelayWedge {
        activity: Arc::clone(activity),
        on_wedged: Box::new(move |_| handled),
    });
    rig.monitor_with(dependencies)
}

#[test]
fn an_unhandled_wedged_relay_reports_a_tagged_silent_stall() {
    let rig = Rig::new();
    let activity = Arc::new(RelayActivity::new());
    let mut monitor = relay_monitor(&rig, &activity, false);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {LOCAL}\n"));
    rig.tick(&mut monitor, secs(12));
    assert_eq!(rig.sink.kinds(), [feedback::SILENT_STALL]);
    let sent = last(&rig);
    assert_eq!(sent.detail.as_deref(), Some("silent_stall"));
    let signals = sent.signals.expect("signals");
    assert_eq!(
        signals,
        PlaybackSignals {
            player: "avpro",
            gateway_wrapped: true,
            relay_contacted: false,
            audio_missing: false,
            stall_reason: Some("relay_wedged"),
        }
    );
    let mut context = FailureContext::default();
    apply_signals(&mut context, &signals);
    assert_eq!(relay_stage(&context), "no_request");
}

#[test]
fn a_wedged_relay_handled_by_the_bypass_sends_no_stall() {
    let rig = Rig::new();
    let activity = Arc::new(RelayActivity::new());
    let mut monitor = relay_monitor(&rig, &activity, true);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {LOCAL}\n"));
    rig.tick(&mut monitor, secs(12));
    assert_eq!(rig.sink.kinds(), Vec::<&str>::new());
}

#[test]
fn a_stall_after_relay_contact_is_reported_as_contacted() {
    let rig = Rig::new();
    let activity = Arc::new(RelayActivity::new());
    let mut monitor = relay_monitor(&rig, &activity, true);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {LOCAL}\n"));
    activity.record("/play/current/index.m3u8");
    rig.tick(&mut monitor, secs(12));
    let signals = last(&rig).signals.expect("signals");
    assert!(signals.relay_contacted);
    assert!(signals.gateway_wrapped);
    assert_eq!(signals.stall_reason, None);
}

#[test]
fn a_stall_keeps_the_player_error_seen_before_it() {
    for (line, expected) in [
        (
            "[AVProVideo] Error: Decoder failure ErrorCode: 0x8007000E\n",
            "decode_failed,code=0x8007000e",
        ),
        (
            "WindowsVideoMedia error 0xc00d36c4 while reading https://media.example/video.mp4\n",
            "unity_media_error,code=0xc00d36c4",
        ),
        (
            "[Video Playback] ERROR: something broke\n",
            "video_playback_error",
        ),
    ] {
        let rig = Rig::new();
        let mut monitor = rig.monitor();
        rig.feed(&mut monitor, &format!("{}\n", opening(PLAYBACK)));
        rig.feed(&mut monitor, line);
        rig.tick(&mut monitor, secs(300));
        assert_eq!(rig.sink.kinds(), [feedback::SILENT_STALL], "{line}");
        let sent = last(&rig);
        assert_eq!(sent.detail.as_deref(), Some(expected));
        let signals = sent.signals.expect("signals");
        assert_eq!(signals.player, "avpro");
        assert!(!signals.gateway_wrapped);
        assert!(!signals.relay_contacted);
    }
}

#[test]
fn a_stall_without_audio_devices_is_tagged_no_audio() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    rig.feed(&mut monitor, "uSpeak: SetInputDevice 0 (0 total)\n");
    rig.feed(&mut monitor, &format!("{}\n", opening(PLAYBACK)));
    rig.tick(&mut monitor, secs(300));
    let signals = last(&rig).signals.expect("signals");
    assert!(signals.audio_missing);
    assert_eq!(signals.stall_reason, Some("no_audio"));
    assert!(rig.output.logs().contains("reason=no_audio"));
}

#[test]
fn a_stall_after_an_untrusted_url_block_is_tagged() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    rig.feed(
        &mut monitor,
        "[Video Playback] Blocked untrusted URL: https://example.test/video.mp4\n",
    );
    rig.feed(&mut monitor, &format!("{}\n", opening(PLAYBACK)));
    rig.tick(&mut monitor, secs(300));
    let signals = last(&rig).signals.expect("signals");
    assert_eq!(signals.stall_reason, Some("untrusted_url"));
}

#[test]
fn playing_feedback_has_no_failure_signals() {
    let rig = Rig::new();
    let mut monitor = rig.monitor();
    rig.feed(&mut monitor, &format!("{}\n", opening(PLAYBACK)));
    rig.feed(
        &mut monitor,
        "[AVProVideo] Using playback path: MF-MediaEngine-Hardware (1280x720@0.00)\n",
    );
    assert_eq!(rig.sink.kinds(), [feedback::PLAYING]);
    assert_eq!(last(&rig).signals, None);
}
