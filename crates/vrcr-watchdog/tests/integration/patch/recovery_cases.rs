use super::*;

#[test]
fn recover_after_restore_now_keeps_the_clean_exit_flag() {
    let rig = Rig::new();
    rig.write_wrapper();
    let vrc = vrc_bundled();
    write(&rig.target, &vrc);
    let patch_manager = rig.manager();
    assert!(patch_manager.restore_now("ctrl-c"));
    patch_manager.recover_from_unclean_shutdown();
    assert!(rig.flag().is_file());
    assert_eq!(rig.entries(), vec!["yt-dlp.exe".to_owned()]);
    assert_eq!(read(&rig.target), vrc);
}

#[test]
fn recover_with_a_clean_exit_flag_consumes_it_and_leaves_tools_alone() {
    let rig = Rig::new();
    write(&rig.target, &wrapper_bytes());
    fs::create_dir_all(&rig.state).unwrap_or_else(|error| panic!("{error}"));
    write(&rig.flag(), b"x");
    let patch_manager = rig.manager();
    patch_manager.recover_from_unclean_shutdown();
    assert!(!rig.flag().exists());
    assert_eq!(read(&rig.target), wrapper_bytes());
}

#[test]
fn recover_restores_the_og_after_an_unclean_exit() {
    let rig = Rig::new();
    let og = vrc_bundled();
    write(&rig.backup, &og);
    write(&rig.target, &wrapper_bytes());
    let patch_manager = rig.manager();
    patch_manager.recover_from_unclean_shutdown();
    assert_eq!(rig.entries(), vec!["yt-dlp.exe".to_owned()]);
    assert_eq!(read(&rig.target), og);
    let output = rig.output.logs();
    let recovery = output
        .lines()
        .find(|line| line.contains("Recovery:"))
        .expect("recovery line");
    assert!(recovery.ends_with("[patch] Recovery: the last run was stopped before it could clean up. Restoring VRChat's yt-dlp from yt-dlp-og.exe."), "{output}");
    assert!(!output.contains("[warn]"), "{output}");
    assert!(output.is_ascii(), "{output}");
}

#[test]
fn recover_clears_a_read_only_orphan_wrapper() {
    let rig = Rig::new();
    write(&rig.target, &wrapper_bytes());
    let mut permissions = fs::metadata(&rig.target)
        .unwrap_or_else(|error| panic!("{error}"))
        .permissions();
    let original_permissions = permissions.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&rig.target, permissions).unwrap_or_else(|error| panic!("{error}"));
    let patch_manager = rig.manager();
    patch_manager.recover_from_unclean_shutdown();
    for name in rig.entries() {
        let path = rig.tools.join(name);
        let _ = fs::set_permissions(&path, original_permissions.clone());
    }
    assert!(!rig.target.exists());
    let mut left = rig
        .entries()
        .into_iter()
        .filter(|name| !name.starts_with("yt-dlp.exe.stale-"));
    assert!(left.next().is_none(), "{:?}", rig.entries());
    let scratch = rig.dir.path().to_string_lossy().to_lowercase();
    assert!(!rig.output.logs().to_lowercase().contains(&scratch));
    assert!(rig.output.logs().contains("[patch][warn] Recovery: previous run exited uncleanly and left our wrapper in Tools with no backup -- removing it. VRChat will re-download its yt-dlp on next session."));
}

#[test]
fn recover_removes_an_orphan_wrapper_known_only_by_its_hash() {
    let rig = Rig::new();
    write(&rig.target, &non_pe(8192));
    let sha = wrapper_identity::sha256_hex(&rig.target).unwrap_or_default();
    fs::create_dir_all(rig.install.join("data")).unwrap_or_else(|error| panic!("{error}"));
    write(
        &rig.install.join("data").join("wrapper_hashes.txt"),
        format!("{sha} v1\n").as_bytes(),
    );
    let patch_manager = rig.manager();
    patch_manager.recover_from_unclean_shutdown();
    assert!(rig.entries().is_empty(), "{:?}", rig.entries());
}

#[test]
fn recover_after_a_kill_mid_restore() {
    let rig = Rig::new();
    let og = vrc_bundled();
    write(&rig.backup, &og);
    let mut stale = rig.target.as_os_str().to_owned();
    stale.push(".stale-x");
    write(Path::new(&stale), &wrapper_bytes());
    let patch_manager = rig.manager();
    patch_manager.recover_from_unclean_shutdown();
    assert_eq!(rig.entries(), vec!["yt-dlp.exe".to_owned()]);
    assert_eq!(read(&rig.target), og);
}
