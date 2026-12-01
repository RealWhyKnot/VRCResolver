use super::*;

#[test]
fn second_store_id_is_tried_only_after_the_first_fails() {
    let installed = Arc::new(AtomicBool::new(false));
    let mut env = Env::new();
    let seen_installed = std::sync::Arc::clone(&installed);
    env.appx = Box::new(move |_| seen_installed.load(Ordering::SeqCst));
    let flip = installed;
    env.winget = Box::new(move |id| {
        if id == "free-id" {
            flip.store(true, Ordering::SeqCst);
            WingetResult::exited(0, "")
        } else {
            WingetResult::exited(1, "This app requires purchase before install.")
        }
    });
    let (_, seen) = run_codecs(&env, &mut CodecState::default());
    assert_eq!(*lock(&env.winget_calls), vec!["paid-id", "free-id"]);
    assert!(seen[0].installed);
    assert_eq!(seen[0].detail, "winget+appx");
}

#[cfg(windows)]
#[test]
fn media_foundation_probe_answers_on_this_machine() {
    let all = codec::probe_all();
    let verified = all.unwrap_or_else(|| panic!("Media Foundation did not start"));
    for text in &verified {
        assert!(wire::EXTENSION_BACKED_VIDEO_CODECS.contains(&text.as_str()));
        assert_eq!(codec::probe_decoder(text), Some(true));
    }
}

#[cfg(windows)]
#[test]
fn parent_process_names_whoever_started_the_test_binary() {
    let parent = vrcr_watchdog::maintenance::describe_parent_process()
        .unwrap_or_else(|| panic!("no parent"));
    let (name, pid) = parent
        .split_once(" pid=")
        .unwrap_or_else(|| panic!("{parent}"));
    assert!(
        !name.is_empty() && !name.contains(' ') && !name.to_lowercase().ends_with(".exe"),
        "{parent}"
    );
    let pid: u32 = pid
        .parse()
        .unwrap_or_else(|error| panic!("{parent}: {error}"));
    assert_ne!(pid, std::process::id());
    let procs = vrcr_shared::windows::list_processes();
    let found = procs
        .iter()
        .find(|process_information| process_information.pid == pid)
        .unwrap_or_else(|| panic!("{parent}"));
    assert_eq!(vrcr_shared::windows::process_stem(&found.executable), name);
    let mine = vrcr_shared::windows::process_start_time(std::process::id());
    let theirs = vrcr_shared::windows::process_start_time(pid);
    if let (Some(mine), Some(theirs)) = (mine, theirs) {
        assert!(theirs <= mine);
    }
}

#[test]
fn describe_parent_handles_missing_and_self_parented_entries() {
    use vrcr_shared::windows::{ProcessInformation, describe_parent};
    let callback = |pid, parent_pid, executable: &str| ProcessInformation {
        pid,
        parent_pid,
        executable: executable.to_owned(),
    };
    let list = vec![
        callback(4, 0, "System"),
        callback(100, 50, "cargo.exe"),
        callback(200, 100, "tests.EXE"),
        callback(300, 300, "odd.exe"),
    ];
    assert_eq!(
        describe_parent(&list, 200).as_deref(),
        Some("cargo pid=100")
    );
    assert_eq!(describe_parent(&list, 100), None);
    assert_eq!(describe_parent(&list, 300), None);
    assert_eq!(describe_parent(&list, 999), None);
    assert_eq!(vrcr_shared::windows::process_stem("a.exe.exe"), "a.exe");
    assert_eq!(vrcr_shared::windows::process_stem(".exe"), ".exe");
    assert_eq!(vrcr_shared::windows::process_stem("VRChat"), "VRChat");
}
