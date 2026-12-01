use super::*;

#[test]
fn tick_backs_up_only_after_the_size_settles() {
    let rig = Rig::new();
    rig.write_wrapper();
    let bundled = signed(bundled_len(), 2048);
    write(&rig.target, &bundled);
    let patch_manager = rig.manager();

    patch_manager.tick_once();
    assert!(!rig.backup.exists());
    assert_eq!(read(&rig.target), bundled);

    patch_manager.tick_once();
    assert_eq!(read(&rig.backup), bundled);
    assert_eq!(read(&rig.target), wrapper_bytes());
}

#[test]
fn tick_refreshes_the_backup_only_from_a_settled_complete_replacement() {
    let rig = Rig::new();
    rig.write_wrapper();
    let wrapper = wrapper_bytes();
    let old_og = signed(bundled_len(), 1024);
    write(&rig.backup, &old_og);
    write(&rig.target, &wrapper);
    let patch_manager = rig.manager();
    patch_manager.tick_once();
    patch_manager.tick_once();
    assert_eq!(read(&rig.target), wrapper);

    let replacement = signed(bundled_len(), 4096);
    let partial = cut(replacement.clone(), 100);
    write(&rig.target, &partial);
    patch_manager.tick_once();
    patch_manager.tick_once();
    assert_eq!(read(&rig.target), partial);
    assert_eq!(read(&rig.backup), old_og);

    write(&rig.target, &replacement);
    patch_manager.tick_once();
    assert_eq!(read(&rig.target), replacement);
    assert_eq!(read(&rig.backup), old_og);

    patch_manager.tick_once();
    assert_eq!(read(&rig.backup), replacement);
    assert_eq!(read(&rig.target), wrapper);
}

#[test]
fn atomic_copy_replaces_the_destination_and_leaves_no_temporary_file() {
    let rig = Rig::new();
    let source = rig.tools.join("source.bin");
    let destination = rig.tools.join("dest.bin");
    write(&source, b"NEW");
    write(&destination, b"OLD");
    atomic_copy(&source, &destination).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(read(&destination), b"NEW");
    assert!(
        !rig.entries()
            .iter()
            .any(|name| name.starts_with("dest.bin.new-"))
    );
}

#[test]
fn atomic_copy_cleans_up_on_failure() {
    let rig = Rig::new();
    let destination = rig.tools.join("dest.bin");
    write(&destination, b"OLD");
    assert!(atomic_copy(&rig.tools.join("missing.bin"), &destination).is_err());
    assert_eq!(read(&destination), b"OLD");
    assert!(
        !rig.entries()
            .iter()
            .any(|name| name.starts_with("dest.bin.new-"))
    );
}
