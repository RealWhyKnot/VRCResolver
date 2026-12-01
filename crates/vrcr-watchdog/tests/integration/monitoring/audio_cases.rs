use super::*;

#[test]
fn a_closed_gate_announces_recovery() {
    let rig = Rig::new().with_gate();
    let mut log_monitor = rig.monitor();
    for count in 1..=3 {
        log_monitor.mark_playback_failure(&format!("{PLAYBACK}{count}"));
    }
    assert!(rig.gate_open());
    rig.clock.advance(health::DEFAULT_COOLDOWN + secs(1));
    let _ = rig
        .gate
        .as_ref()
        .map(|health_gate| health_gate.should_short_circuit(true, SOURCE));
    rig.feed(
        &mut log_monitor,
        &format!("[AVProVideo] Opening {PLAYBACK}\nfwidth=1280 fheight=720\n"),
    );
    assert!(
        rig.output
            .logs()
            .contains("resolver restored -- mesh resolving re-enabled"),
        "{}",
        rig.output.logs()
    );
}

#[test]
fn audio_device_count_is_tracked_once_per_change() {
    let rig = Rig::new();
    let mut log_monitor = rig.monitor();
    let none = "2026.09.29 13:23:29 Debug      -  uSpeak: SetInputDevice 0 (0 total, index out of range, setting to default device) 'No device available'\n";
    rig.feed(&mut log_monitor, none);
    assert!(log_monitor.audio_devices_missing());
    rig.feed(&mut log_monitor, none);
    assert!(log_monitor.audio_devices_missing());
    rig.feed(
        &mut log_monitor,
        "2026.09.29 13:26:28 Debug      -  uSpeak: SetInputDevice 0 (5 total) 'Microphone (2- fifine Microphone)'\n",
    );
    assert!(!log_monitor.audio_devices_missing());
    assert_eq!(rig.probes.load(Ordering::SeqCst), 1);
    let text = rig.output.logs();
    assert_eq!(text.matches("VRChat found no audio devices").count(), 1);
    assert!(text.contains("VRChat's audio devices are back"));
}

#[test]
fn audio_helpers_match_the_csharp_tables() {
    assert_eq!(
        audio::no_sound_reason(&AudioCheck::new(
            AudioState::InUse,
            Some("Speakers (3- fifine Microphone)")
        )),
        "Windows' default playback device 'Speakers (3- fifine Microphone)' is held by another app in exclusive mode (Voicemeeter, ASIO or KS outputs can do this)"
    );
    assert!(
        audio::no_sound_reason(&AudioCheck::new(AudioState::InUse, None))
            .starts_with("Windows' default playback device is held")
    );
    assert_eq!(
        audio::no_sound_reason(&AudioCheck::new(AudioState::NoDevice, None)),
        "Windows has no default playback device"
    );
    for (code, state) in [
        (0, AudioState::Ok),
        (4, AudioState::InUse),
        (2, AudioState::NoDevice),
        (6, AudioState::NoDevice),
        (1, AudioState::Unknown),
    ] {
        assert_eq!(audio::classify(code), state, "{code}");
    }
    assert_eq!(
        audio::from_probe(DefaultOutput::NoDevices).state,
        AudioState::NoDevice
    );
    assert_eq!(
        audio::from_probe(DefaultOutput::NoPreferred).state,
        AudioState::NoDevice
    );
    assert_eq!(
        audio::from_probe(DefaultOutput::Unknown).state,
        AudioState::Unknown
    );
    assert_eq!(
        audio::from_probe(DefaultOutput::Opened {
            result: 4,
            device: Some("Out".to_owned())
        }),
        AudioCheck::new(AudioState::InUse, Some("Out"))
    );
    assert!(AudioCheck::new(AudioState::InUse, None).blocks_playback());
    assert!(!AudioCheck::new(AudioState::Unknown, None).blocks_playback());
}

#[test]
fn the_real_audio_probe_returns() {
    let check = audio::check_default();
    assert!(
        check
            .device
            .as_deref()
            .is_none_or(|detail| !detail.is_empty())
    );
}
