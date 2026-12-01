use super::*;

#[test]
fn repair_reapplies_the_wrapper_without_waiting_for_the_ticker() {
    let rig = Rig::new();
    rig.write_wrapper();
    let original = vrc_bundled();
    write(&rig.target, &original);
    let manager = rig.manager();
    assert!(manager.wrapper_missing());
    assert_eq!(manager.repair_wrapper(), Some(true));
    assert_eq!(read(&rig.target), wrapper_bytes());
    assert_eq!(read(&rig.backup), original);
    assert!(!manager.wrapper_missing());
    assert_eq!(manager.repair_wrapper(), Some(false));
    assert!(manager.restore_now("console-close"));
    assert_eq!(manager.repair_wrapper(), None);
    assert_eq!(read(&rig.target), original);
}

#[test]
fn wrapper_returning_after_missing_episode_resumes_backup_and_install() {
    let rig = Rig::new();
    let vrc = vrc_bundled();
    write(&rig.backup, &vrc);
    let patch_manager = rig.manager();
    for _ in 0..3 {
        patch_manager.tick_once();
    }
    assert_eq!(read(&rig.target), vrc);
    assert!(!rig.backup.exists());

    rig.write_wrapper();
    for _ in 0..3 {
        patch_manager.tick_once();
    }
    assert_eq!(read(&rig.backup), vrc);
    assert_eq!(read(&rig.target), wrapper_bytes());
}

#[test]
fn unknown_target_is_never_mutated() {
    let rig = Rig::new();
    rig.write_wrapper();
    let small = non_pe(4096);
    write(&rig.target, &small);
    let patch_manager = rig.manager();
    for _ in 0..3 {
        patch_manager.tick_once();
    }
    assert_eq!(read(&rig.target), small);
    assert!(!rig.backup.exists());
    assert_eq!(
        rig.output
            .logs()
            .matches("not classified as ours or VRChat-bundled")
            .count(),
        1
    );
}

#[test]
fn partial_vrchat_update_waits_quietly_then_reapplies() {
    let rig = Rig::new();
    rig.write_wrapper();
    let vrc = vrc_bundled();
    write(&rig.backup, &vrc);
    write(&rig.target, &wrapper_bytes());
    let patch_manager = rig.manager();
    patch_manager.tick_once();
    write(&rig.target, &vrc[..1024 * 1024]);
    patch_manager.tick_once();
    write(&rig.target, &vrc);
    patch_manager.tick_once();
    patch_manager.tick_once();
    assert_eq!(read(&rig.target), wrapper_bytes());
    assert_eq!(read(&rig.backup), vrc);
    let logs = rig.output.logs();
    assert_eq!(logs.matches("neither our wrapper").count(), 0);
    assert_eq!(logs.matches("wrapper re-applied").count(), 1);
    assert_eq!(rig.log_text().matches("still being written").count(), 1);
}

#[test]
fn settled_foreign_target_is_reported_once() {
    let rig = Rig::new();
    rig.write_wrapper();
    write(&rig.backup, &vrc_bundled());
    let foreign = non_pe(4096);
    write(&rig.target, &foreign);
    let patch_manager = rig.manager();
    for _ in 0..4 {
        patch_manager.tick_once();
    }
    assert_eq!(read(&rig.target), foreign);
    assert_eq!(rig.output.logs().matches("neither our wrapper").count(), 1);
}

#[test]
fn target_in_use_is_false_when_idle_or_missing() {
    let rig = Rig::new();
    write(&rig.target, b"stub");
    assert!(!is_target_in_use(&rig.target));
    assert!(!is_target_in_use(&rig.tools.join("does-not-exist.exe")));
    assert!(!is_target_in_use(
        &rig.tools.join("no-such-dir").join("yt-dlp.exe")
    ));
}

#[cfg(windows)]
#[test]
fn target_in_use_is_true_for_any_open_handle() {
    use std::os::windows::fs::OpenOptionsExt;
    let rig = Rig::new();
    write(&rig.target, b"stub");
    for (share, write_access) in [(0u32, false), (1, false), (3, true)] {
        let holder = OpenOptions::new()
            .read(true)
            .write(write_access)
            .share_mode(share)
            .open(&rig.target)
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(is_target_in_use(&rig.target), "share={share}");
        drop(holder);
    }
    let _ = File::open(&rig.target);
    assert!(!is_target_in_use(&rig.target));
}
