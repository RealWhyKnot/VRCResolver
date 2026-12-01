use super::*;

#[test]
fn missing_wrapper_with_backup_restores_once_and_never_moves_target_again() {
    let rig = Rig::new();
    let vrc = vrc_bundled();
    write(&rig.backup, &vrc);
    let patch_manager = rig.manager();

    patch_manager.tick_once();
    assert!(rig.target.is_file());
    assert!(!rig.backup.exists());
    assert_eq!(read(&rig.target).len(), vrc.len());

    let before = rig.snapshot();
    for _ in 0..5 {
        patch_manager.tick_once();
    }
    assert_eq!(rig.snapshot(), before);
    assert_eq!(read(&rig.target), vrc);
    assert_eq!(
        rig.output
            .logs()
            .matches("our yt-dlp wrapper is missing")
            .count(),
        1
    );
}

#[test]
fn restore_now_after_patch_leaves_only_vanilla_and_writes_the_flag() {
    let rig = Rig::new();
    rig.write_wrapper();
    let vrc = vrc_bundled();
    write(&rig.target, &vrc);
    let patch_manager = rig.manager();
    patch_manager.tick_once();
    patch_manager.tick_once();
    assert!(wrapper_identity::contains_marker(&rig.target));
    assert!(rig.backup.is_file());

    assert!(patch_manager.restore_now("test"));

    assert_eq!(rig.entries(), vec!["yt-dlp.exe".to_owned()]);
    assert_eq!(read(&rig.target), vrc);
    assert!(rig.flag().is_file());
    let log = rig.log_text();
    let lines: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("[patch] restore (test): "))
        .collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(
        lines[0].contains("[patch] restore (test): Restored "),
        "{}",
        lines[0]
    );
    assert!(lines[0].ends_with(" flag=written"), "{}", lines[0]);
}

#[test]
fn restore_now_logs_a_failed_flag_write_by_error_kind_only() {
    let rig = Rig::new();
    rig.write_wrapper();
    let vrc = vrc_bundled();
    write(&rig.target, &vrc);
    fs::create_dir_all(rig.flag()).unwrap_or_else(|error| panic!("{error}"));
    let patch_manager = rig.manager();
    patch_manager.tick_once();
    patch_manager.tick_once();

    assert!(patch_manager.restore_now("console-close"));

    assert_eq!(rig.entries(), vec!["yt-dlp.exe".to_owned()]);
    assert_eq!(read(&rig.target), vrc);
    assert!(!rig.flag().is_file());
    let log = rig.log_text();
    let line = log
        .lines()
        .find(|line| line.contains("[patch] restore (console-close): "))
        .unwrap_or_else(|| panic!("{log}"));
    assert!(line.contains(" flag=failed ("), "{line}");
    assert!(line.ends_with(')'), "{line}");
    let scratch = rig.dir.path().to_string_lossy().to_lowercase();
    assert!(!line.to_lowercase().contains(&scratch), "{line}");
    assert!(!line.contains("clean_exit"), "{line}");
}

#[test]
fn restore_now_racing_a_running_loop_never_leaves_the_wrapper() {
    let rig = Rig::new();
    rig.write_wrapper();
    let vrc = vrc_bundled();
    for index in 0..50u64 {
        for name in rig.entries() {
            fs::remove_file(rig.tools.join(name)).unwrap_or_else(|error| panic!("{error}"));
        }
        write(&rig.target, &vrc);
        let patch_manager = rig.manager_with(Some(rig.tools.clone()), Duration::from_millis(20));
        assert!(patch_manager.start());
        std::thread::sleep(Duration::from_millis(index % 10 * 7));
        assert!(patch_manager.restore_now(&format!("race {index}")));
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(
            rig.entries(),
            vec!["yt-dlp.exe".to_owned()],
            "iteration {index}"
        );
        assert_eq!(read(&rig.target), vrc, "iteration {index}");
    }
}

#[test]
fn tick_after_restore_now_does_not_reapply() {
    let rig = Rig::new();
    rig.write_wrapper();
    let vrc = vrc_bundled();
    write(&rig.target, &vrc);
    let patch_manager = rig.manager();
    patch_manager.tick_once();
    patch_manager.tick_once();
    assert!(patch_manager.restore_now("test"));
    for _ in 0..4 {
        patch_manager.tick_once();
    }
    assert_eq!(rig.entries(), vec!["yt-dlp.exe".to_owned()]);
    assert_eq!(read(&rig.target), vrc);
}

#[test]
fn restore_now_without_a_tools_folder_still_writes_the_flag() {
    let rig = Rig::new();
    rig.write_wrapper();
    let patch_manager = rig.manager_with(None, Duration::from_secs(3));
    assert!(patch_manager.restore_now("patch-refused"));
    assert!(rig.flag().is_file());
}

#[test]
fn restore_helper_moves_the_og_into_place() {
    let rig = Rig::new();
    write(&rig.target, b"PATCHED");
    write(&rig.backup, b"VANILLA");
    assert!(restore_ytdlp_in_tools(
        &rig.tools,
        None,
        &rig.console(),
        &Log::disabled()
    ));
    assert_eq!(read(&rig.target), b"VANILLA");
    assert_eq!(rig.entries().len(), 1);
}

#[cfg(windows)]
#[test]
fn restore_helper_fails_when_the_target_is_fully_locked() {
    use std::os::windows::fs::OpenOptionsExt;
    let rig = Rig::new();
    write(&rig.target, b"PATCHED");
    write(&rig.backup, b"VANILLA");
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&rig.target)
        .unwrap_or_else(|error| panic!("{error}"));
    let ok = restore_ytdlp_in_tools(&rig.tools, None, &rig.console(), &Log::disabled());
    drop(lock);
    assert!(!ok);
    assert!(rig.backup.is_file());
    assert!(rig.output.logs().contains("restore error: "));
}

#[test]
fn restore_helper_is_not_a_failure_when_the_target_is_not_ours() {
    let rig = Rig::new();
    write(&rig.target, b"PATCHED");
    assert!(restore_ytdlp_in_tools(
        &rig.tools,
        None,
        &rig.console(),
        &Log::disabled()
    ));
    assert_eq!(read(&rig.target), b"PATCHED");
}

#[test]
fn restore_helper_fails_for_a_missing_directory() {
    let rig = Rig::new();
    assert!(!restore_ytdlp_in_tools(
        &rig.tools.join("does-not-exist"),
        None,
        &rig.console(),
        &Log::disabled()
    ));
}
