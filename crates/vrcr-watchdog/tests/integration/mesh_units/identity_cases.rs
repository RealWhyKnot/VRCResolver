use super::*;

#[test]
fn identity_first_call_generates_and_persists() {
    let id_file = id_file();
    assert!(!id_file.path.exists());
    let id = load_or_create(&id_file.path);
    assert!(is_simple_guid(&id), "{id}");
    assert_eq!(read_trimmed(&id_file.path), id);
}

#[test]
fn identity_later_calls_return_the_same_id() {
    let id_file = id_file();
    let first = load_or_create(&id_file.path);
    assert_eq!(load_or_create(&id_file.path), first);
    assert_eq!(load_or_create(&id_file.path), first);
}

#[test]
fn identity_corrupt_file_is_regenerated() {
    let id_file = id_file();
    fs::write(&id_file.path, "not-a-guid").unwrap_or_else(|error| panic!("{error}"));
    let id = load_or_create(&id_file.path);
    assert!(is_simple_guid(&id));
    assert_eq!(read_trimmed(&id_file.path), id);
    assert_eq!(load_or_create(&id_file.path), id);
}

#[test]
fn identity_surrounding_whitespace_is_accepted() {
    let id_file = id_file();
    let text = uuid::Uuid::new_v4().simple().to_string();
    fs::write(&id_file.path, format!("  {text}\r\n")).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(load_or_create(&id_file.path), text);
}

#[test]
fn identity_dashed_guid_is_rejected() {
    let id_file = id_file();
    let uuid = uuid::Uuid::new_v4();
    fs::write(&id_file.path, uuid.hyphenated().to_string())
        .unwrap_or_else(|error| panic!("{error}"));
    let id = load_or_create(&id_file.path);
    assert_ne!(id, uuid.simple().to_string());
    assert!(is_simple_guid(&id));
}

#[test]
fn identity_write_leaves_no_temporary_file() {
    let id_file = id_file();
    load_or_create(&id_file.path);
    assert!(id_file.path.exists());
    assert!(!identity::sibling(&id_file.path, ".new").exists());
}

#[test]
fn identity_missing_parent_dirs_are_created() {
    let id_file = id_file();
    let deep = id_file
        .dir
        .join("subdir")
        .join("nested")
        .join(identity::FILE_NAME);
    let id = load_or_create(&deep);
    assert!(is_simple_guid(&id));
    assert!(deep.exists());
}

#[test]
fn identity_oversized_file_is_replaced() {
    let id_file = id_file();
    let cap = usize::try_from(identity::MAX_FILE_BYTES).unwrap_or(256);
    fs::write(&id_file.path, vec![0u8; cap + 1]).unwrap_or_else(|error| panic!("{error}"));
    let id = load_or_create(&id_file.path);
    assert!(is_simple_guid(&id));
    assert_eq!(read_trimmed(&id_file.path), id);
    assert_eq!(
        fs::metadata(&id_file.path)
            .map(|metadata| metadata.len())
            .unwrap_or(0),
        32
    );
}

#[test]
fn identity_parse_lowercases_and_checks_length() {
    assert_eq!(
        parse_simple_guid("ABCDEF0123456789ABCDEF0123456789").as_deref(),
        Some("abcdef0123456789abcdef0123456789")
    );
    assert_eq!(parse_simple_guid("abc"), None);
    assert_eq!(parse_simple_guid("zbcdef0123456789abcdef0123456789"), None);
}

#[cfg(windows)]
#[test]
fn identity_survives_a_brief_lock() {
    let id_file = id_file();
    let stored = load_or_create(&id_file.path);
    let mut lock = Some(lock_exclusively(&id_file.path));
    let mut waits = Vec::new();
    let id = load_or_create_with(&id_file.path, &mut |duration| {
        waits.push(duration);
        drop(lock.take());
    });
    assert_eq!(waits, vec![Duration::from_millis(50)]);
    assert_eq!(id, stored);
    assert_eq!(read_trimmed(&id_file.path), stored);
}

#[cfg(windows)]
#[test]
fn identity_does_not_overwrite_a_locked_file() {
    let id_file = id_file();
    let stored = load_or_create(&id_file.path);
    let before: Vec<_> = list(&id_file.dir);
    let id = {
        let _lock = lock_exclusively(&id_file.path);
        load_or_create(&id_file.path)
    };
    assert!(is_simple_guid(&id));
    assert_ne!(id, stored);
    assert_eq!(read_trimmed(&id_file.path), stored);
    assert_eq!(list(&id_file.dir), before);
}

#[cfg(windows)]
#[test]
fn identity_failed_save_cleans_its_temporary_file() {
    let id_file = id_file();
    fs::write(&id_file.path, "corrupt").unwrap_or_else(|error| panic!("{error}"));
    let id = {
        let _lock = lock_exclusively(&id_file.path);
        load_or_create(&id_file.path)
    };
    assert!(is_simple_guid(&id));
    assert!(!identity::sibling(&id_file.path, ".new").exists());
}
