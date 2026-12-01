use super::*;

#[test]
fn tick_does_not_back_up_a_truncated_signed_binary() {
    let rig = Rig::new();
    rig.write_wrapper();
    let truncated = cut(signed(bundled_len(), 2048), 100);
    write(&rig.target, &truncated);
    let patch_manager = rig.manager();
    patch_manager.tick_once();
    patch_manager.tick_once();
    assert!(!rig.backup.exists());
    assert_eq!(read(&rig.target), truncated);
    assert!(
        rig.output
            .logs()
            .contains("does not look like a complete download yet")
    );
}

#[test]
fn tick_waits_while_the_target_is_still_growing() {
    let rig = Rig::new();
    rig.write_wrapper();
    let mib = 1024 * 1024;
    let bundled = signed(12 * mib, 2048);
    let patch_manager = rig.manager();
    let mut written = 0;
    for up_to in [4 * mib, 11 * mib, 12 * mib] {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&rig.target)
            .unwrap_or_else(|error| panic!("{error}"));
        file.write_all(&bundled[written..up_to])
            .unwrap_or_else(|error| panic!("{error}"));
        drop(file);
        written = up_to;
        patch_manager.tick_once();
        assert!(!rig.backup.exists());
    }
    patch_manager.tick_once();
    assert_eq!(read(&rig.backup), bundled);
}

#[cfg(windows)]
#[test]
fn tick_reapply_with_a_running_target_defers_quietly() {
    use std::os::windows::process::CommandExt;
    let rig = Rig::new();
    rig.write_wrapper();
    write(&rig.backup, &vrc_bundled());
    let ping = ping_padded_past_the_ceiling();
    write(&rig.target, &ping);
    let patch_manager = rig.manager();
    let mut child = std::process::Command::new(&rig.target)
        .args(["-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .unwrap_or_else(|error| panic!("{error}"));
    for _ in 0..3 {
        patch_manager.tick_once();
    }
    let still_running = child
        .try_wait()
        .unwrap_or_else(|error| panic!("{error}"))
        .is_none();
    let target_now = read(&rig.target);
    let leftovers: Vec<String> = rig
        .entries()
        .into_iter()
        .filter(|name| name.contains(".new-"))
        .collect();
    let _ = child.kill();
    let _ = child.wait();
    assert!(still_running);
    assert_eq!(target_now, ping);
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !wrapper_identity::contains_marker(&rig.target) {
        assert!(
            std::time::Instant::now() < deadline,
            "the wrapper was never re-applied after the child exited: {}",
            rig.output.logs()
        );
        patch_manager.tick_once();
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(read(&rig.target), wrapper_bytes());
    assert_eq!(read(&rig.backup), ping);
}

#[test]
fn start_refuses_without_a_tools_folder_wrapper_or_vrchat_binary() {
    let rig = Rig::new();
    let none = rig.manager_with(None, Duration::from_secs(3));
    assert!(!none.start());
    assert!(rig.output.logs().contains("VRChat Tools folder not found"));

    let patch_manager = rig.manager();
    assert!(!patch_manager.start());
    assert!(rig.output.logs().contains("patched yt-dlp.exe is missing"));

    rig.write_wrapper();
    assert!(!patch_manager.start());
    assert_eq!(
        rig.output.text(),
        "  VRCResolver couldn't find VRChat's video player. Open VRChat once, then open VRCResolver again.\n  A file VRCResolver needs is missing. Reinstall VRCResolver.\n  VRChat hasn't downloaded its video player yet. Open VRChat once, then open VRCResolver again.\n"
    );
    assert!(
        rig.output
            .logs()
            .contains("hasn't shipped its own yt-dlp.exe yet")
    );

    write(&rig.target, &vrc_bundled());
    fs::create_dir_all(&rig.state).unwrap_or_else(|error| panic!("{error}"));
    write(&rig.state.join("halt.flag"), b"x");
    assert!(patch_manager.start());
    assert!(patch_manager.start());
    assert!(!rig.state.join("halt.flag").exists());
    assert!(patch_manager.restore_now("test"));
}

#[test]
fn our_wrapper_without_a_backup_is_removed() {
    let rig = Rig::new();
    rig.write_wrapper();
    write(&rig.target, &wrapper_bytes());
    let patch_manager = rig.manager();
    patch_manager.tick_once();
    assert!(!rig.target.exists());
    assert!(
        rig.output
            .logs()
            .contains("removed the wrapper so VRChat redownloads")
    );
}

#[test]
fn waiting_state_is_reported_once() {
    let rig = Rig::new();
    rig.write_wrapper();
    let patch_manager = rig.manager();
    for _ in 0..4 {
        patch_manager.tick_once();
    }
    assert_eq!(
        rig.output
            .logs()
            .matches("VRChat has not installed yt-dlp yet")
            .count(),
        1
    );
}

#[test]
fn vrc_process_state_names_the_oldest_process() {
    assert_eq!(
        vrc_process_state_line(&[]),
        "VRChat not detected -- patch will apply immediately."
    );
    let callback = |seconds: u64| Some(UNIX_EPOCH + Duration::from_secs(seconds));
    assert_eq!(
        vrc_process_state_line(&[
            (10, callback(1_790_704_900)),
            (7, callback(1_790_704_800)),
            (12, None)
        ]),
        "VRChat is currently running (PID 7, started 2026-09-29T18:00:00Z) -- patch will apply when yt-dlp.exe isn't actively in use."
    );
    assert_eq!(
        vrc_process_state_line(&[(42, None)]),
        "VRChat is currently running (PID 42, started <unknown>) -- patch will apply when yt-dlp.exe isn't actively in use."
    );
}
