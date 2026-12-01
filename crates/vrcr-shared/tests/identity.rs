use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;
use vrcr_shared::wrapper_identity::{self, WrapperKind};
use vrcr_shared::{legacy, paths};

struct Scratch(TempDir);

impl Scratch {
    fn new() -> Self {
        Self(tempfile::tempdir().expect("local test fixture operation must succeed"))
    }

    fn file(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.0.path().join(name);
        fs::write(&path, content).expect("local test fixture operation must succeed");
        path
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(&path).expect("local test fixture operation must succeed");
        path
    }
}

fn pattern(len: usize, multiplier: usize) -> Vec<u8> {
    (0..len)
        .map(|index| {
            u8::try_from((index * multiplier) & 0xFF).expect("masked fixture value fits one byte")
        })
        .collect()
}

fn with_marker_at(len: usize, at: usize, marker: &[u8]) -> Vec<u8> {
    let mut bytes = pattern(len, 31);
    bytes[at..at + marker.len()].copy_from_slice(marker);
    bytes
}

#[test]
fn contains_marker_finds_an_embedded_marker_only() {
    let scratch = Scratch::new();
    assert!(wrapper_identity::contains_marker(&scratch.file(
        "m.bin",
        &with_marker_at(4096, 1234, &wrapper_identity::marker())
    )));
    assert!(!wrapper_identity::contains_marker(
        &scratch.file("r.bin", &pattern(4096, 17))
    ));
    assert!(!wrapper_identity::contains_marker(
        &scratch.path("missing.bin")
    ));
    assert!(!wrapper_identity::contains_marker(
        &scratch.file("e.bin", &[])
    ));
}

#[test]
fn contains_marker_skips_files_over_the_scan_cap() {
    let scratch = Scratch::new();
    let len = usize::try_from(wrapper_identity::MAX_SCAN_BYTES).unwrap() + (1 << 20);
    let path = scratch.file(
        "big.bin",
        &with_marker_at(len, 256, &wrapper_identity::marker()),
    );
    assert!(!wrapper_identity::contains_marker(&path));
}

#[test]
fn classify_recognises_current_and_legacy_markers() {
    let scratch = Scratch::new();
    let ours = scratch.file(
        "ours.bin",
        &with_marker_at(8192, 256, &wrapper_identity::marker()),
    );
    assert_eq!(wrapper_identity::classify(&ours, None), WrapperKind::Ours);
    let old = scratch.file(
        "legacy.bin",
        &with_marker_at(8192, 512, &legacy::wrapper_marker()),
    );
    assert!(wrapper_identity::contains_marker(&old));
    assert_eq!(wrapper_identity::classify(&old, None), WrapperKind::Ours);
}

#[test]
fn marker_is_the_current_generation() {
    let bytes = wrapper_identity::marker();
    assert!(bytes.starts_with(b"VRCRESOLVER_WRAPPER_MARKER_v1:"));
    assert_ne!(bytes, legacy::wrapper_marker());
}

#[test]
fn classify_splits_unknown_binaries_by_size() {
    let scratch = Scratch::new();
    let big = usize::try_from(wrapper_identity::OURS_SIZE_CEILING).unwrap() + 4096;
    assert_eq!(
        wrapper_identity::classify(&scratch.file("large.bin", &pattern(big, 7)), None),
        WrapperKind::VrcBundledYtDlp
    );
    assert_eq!(
        wrapper_identity::classify(&scratch.file("small.bin", &pattern(3 << 20, 13)), None),
        WrapperKind::Unknown
    );
    assert_eq!(
        wrapper_identity::classify(&scratch.path("ghost.bin"), None),
        WrapperKind::Unknown
    );
}

#[test]
fn classify_trusts_the_known_hash_list() {
    let scratch = Scratch::new();
    let candidate = scratch.file("prior.bin", &pattern(2 << 20, 11));
    let sha = wrapper_identity::sha256_hex(&candidate).unwrap();
    let list = scratch.file(
        "wrapper_hashes.txt",
        format!("# old prior-release wrappers\n{sha}  2026.5.10.4  2026-05-10T00:00:00Z\n")
            .as_bytes(),
    );
    assert_eq!(
        wrapper_identity::classify(&candidate, Some(&list)),
        WrapperKind::Ours
    );
    let other = scratch.file("nolist.bin", &pattern(3 << 20, 1));
    assert_eq!(
        wrapper_identity::classify(&other, Some(&scratch.path("no-such-list.txt"))),
        WrapperKind::Unknown
    );
}

#[test]
fn known_hash_list_ignores_comments_and_case() {
    let scratch = Scratch::new();
    let list = scratch.file(
        "list.txt",
        b"# header comment\n\n  \nAbC123  v1  2026-01-01\n# trailing\n",
    );
    assert!(wrapper_identity::known_hash_list_contains(&list, "abc123"));
    assert!(wrapper_identity::known_hash_list_contains(&list, "ABC123"));
    assert!(!wrapper_identity::known_hash_list_contains(
        &list, "deadbeef"
    ));
}

#[test]
fn sha256_matches_the_known_empty_digest() {
    let scratch = Scratch::new();
    assert_eq!(
        wrapper_identity::sha256_hex(&scratch.file("empty.bin", &[])).as_deref(),
        Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
    );
}

const PE_OFFSET: usize = 0x80;
const FIXTURE_LEN: usize = 64 * 1024;
const COOKIE_TRAILER: usize = 80;

fn directories(pe32_plus: bool) -> usize {
    PE_OFFSET + 24 + if pe32_plus { 112 } else { 96 }
}

fn skeleton(len: usize, pe32_plus: bool) -> Vec<u8> {
    let mut bytes: Vec<u8> = (0..len)
        .map(|index| {
            u8::try_from((index * 7 + 1) & 0xFF).expect("masked fixture value fits one byte")
        })
        .collect();
    let dirs = directories(pe32_plus);
    bytes[PE_OFFSET..dirs + 16 * 8].fill(0);
    bytes[0] = b'M';
    bytes[1] = b'Z';
    bytes[0x3C..0x40].copy_from_slice(
        &u32::try_from(PE_OFFSET)
            .expect("local test fixture operation must succeed")
            .to_le_bytes(),
    );
    bytes[PE_OFFSET..PE_OFFSET + 4].copy_from_slice(b"PE\0\0");
    let magic: u16 = if pe32_plus { 0x20B } else { 0x10B };
    bytes[PE_OFFSET + 24..PE_OFFSET + 26].copy_from_slice(&magic.to_le_bytes());
    bytes
}

fn signed(len: usize, pe32_plus: bool) -> Vec<u8> {
    let mut bytes = skeleton(len, pe32_plus);
    let cert = 2048u32;
    let dirs = directories(pe32_plus);
    bytes[dirs + 32..dirs + 36].copy_from_slice(
        &(u32::try_from(len).expect("local test fixture operation must succeed") - cert)
            .to_le_bytes(),
    );
    bytes[dirs + 36..dirs + 40].copy_from_slice(&cert.to_le_bytes());
    bytes
}

#[derive(Clone, Copy)]
enum FixtureFormat {
    Pe32,
    Pe32Plus,
}

fn unsigned(len: usize, cookie: bool, format: FixtureFormat) -> Vec<u8> {
    let mut bytes = skeleton(len, matches!(format, FixtureFormat::Pe32Plus));
    if cookie {
        let at = len - wrapper_identity::PYINSTALLER_COOKIE.len() - COOKIE_TRAILER;
        bytes[at..at + wrapper_identity::PYINSTALLER_COOKIE.len()]
            .copy_from_slice(wrapper_identity::PYINSTALLER_COOKIE);
        bytes[at + wrapper_identity::PYINSTALLER_COOKIE.len()..].fill(0);
    }
    bytes
}

fn cut(mut bytes: Vec<u8>, count: usize) -> Vec<u8> {
    bytes.truncate(bytes.len() - count);
    bytes
}

#[test]
fn looks_complete_follows_the_certificate_table_or_the_cookie() {
    let scratch = Scratch::new();
    let mut trailing = signed(FIXTURE_LEN, true);
    trailing.extend_from_slice(&[0u8; 16]);
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        ("signed-complete", signed(FIXTURE_LEN, true), true),
        (
            "signed-cut-short",
            cut(signed(FIXTURE_LEN, true), 100),
            false,
        ),
        ("signed-pe32-complete", signed(FIXTURE_LEN, false), true),
        ("signed-with-trailing-bytes", trailing, false),
        (
            "unsigned-with-cookie",
            unsigned(FIXTURE_LEN, true, FixtureFormat::Pe32Plus),
            true,
        ),
        (
            "unsigned-pe32-with-cookie",
            unsigned(FIXTURE_LEN, true, FixtureFormat::Pe32),
            true,
        ),
        (
            "unsigned-without-cookie",
            unsigned(FIXTURE_LEN, false, FixtureFormat::Pe32Plus),
            false,
        ),
        (
            "unsigned-cookie-cut-off",
            cut(
                unsigned(FIXTURE_LEN, true, FixtureFormat::Pe32Plus),
                COOKIE_TRAILER + 4,
            ),
            false,
        ),
        (
            "non-pe",
            (0..FIXTURE_LEN)
                .map(|index| {
                    u8::try_from((index * 7 + 1) & 0xFF)
                        .expect("masked fixture value fits one byte")
                })
                .collect(),
            false,
        ),
        ("empty", Vec::new(), false),
        (
            "header-only",
            signed(FIXTURE_LEN, true)[..0x90].to_vec(),
            false,
        ),
    ];
    for (name, content, expected) in cases {
        let path = scratch.file(&format!("{name}.exe"), &content);
        assert_eq!(wrapper_identity::looks_complete(&path), expected, "{name}");
    }
    assert!(!wrapper_identity::looks_complete(
        &scratch.path("ghost.exe")
    ));
}

#[test]
fn looks_complete_rejects_wild_offsets() {
    let scratch = Scratch::new();
    let mut wild = signed(FIXTURE_LEN, true);
    wild[0x3C..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(!wrapper_identity::looks_complete(
        &scratch.file("wild-offset.exe", &wild)
    ));
    let mut cert = signed(FIXTURE_LEN, true);
    let dirs = directories(true);
    cert[dirs + 32..dirs + 36].copy_from_slice(&u32::MAX.to_le_bytes());
    cert[dirs + 36..dirs + 40].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(!wrapper_identity::looks_complete(
        &scratch.file("wild-cert.exe", &cert)
    ));
}

#[test]
fn looks_complete_reads_a_file_still_open_for_writing() {
    use std::io::Write;
    let scratch = Scratch::new();
    let path = scratch.path("downloading.exe");
    let mut writer = fs::File::create(&path).unwrap();
    writer.write_all(&signed(FIXTURE_LEN, true)).unwrap();
    writer.flush().unwrap();
    assert!(wrapper_identity::looks_complete(&path));
}

fn quiet() -> impl FnMut(String) {
    |_| {}
}

#[test]
fn copy_legacy_root_copies_state_skips_logs_and_leaves_the_source() {
    let scratch = Scratch::new();
    let legacy = scratch.dir("legacy");
    fs::write(legacy.join("settings.json"), "{}").unwrap();
    fs::create_dir_all(legacy.join("crashes")).unwrap();
    fs::write(legacy.join("crashes").join("crash-1.log"), "boom").unwrap();
    fs::create_dir_all(legacy.join("logs")).unwrap();
    fs::write(legacy.join("logs").join("watchdog-1.log"), "noise").unwrap();
    let new_root = scratch.path("renamed");
    paths::copy_legacy_root(&legacy, &new_root, &mut quiet()).unwrap();
    assert_eq!(
        fs::read_to_string(new_root.join("settings.json")).unwrap(),
        "{}"
    );
    assert_eq!(
        fs::read_to_string(new_root.join("crashes").join("crash-1.log")).unwrap(),
        "boom"
    );
    assert!(!new_root.join("logs").exists());
    assert!(new_root.join(paths::RENAME_MARKER).is_file());
    assert!(legacy.join("settings.json").is_file());
    assert!(legacy.join("logs").join("watchdog-1.log").is_file());
}

#[test]
fn copy_legacy_root_never_overwrites_and_is_idempotent() {
    let scratch = Scratch::new();
    let legacy = scratch.dir("legacy");
    fs::write(legacy.join("settings.json"), "OLD").unwrap();
    fs::write(legacy.join("client_id.txt"), "id-1").unwrap();
    let new_root = scratch.dir("renamed");
    fs::write(new_root.join("settings.json"), "NEW").unwrap();
    paths::copy_legacy_root(&legacy, &new_root, &mut quiet()).unwrap();
    assert_eq!(
        fs::read_to_string(new_root.join("settings.json")).unwrap(),
        "NEW"
    );
    assert!(paths::renamed_root_already_populated(&new_root));
    fs::write(new_root.join("client_id.txt"), "id-2").unwrap();
    paths::copy_legacy_root(&legacy, &new_root, &mut quiet()).unwrap();
    assert_eq!(
        fs::read_to_string(new_root.join("client_id.txt")).unwrap(),
        "id-2"
    );
}

#[test]
fn renamed_root_gate_uses_the_marker_or_any_content() {
    let scratch = Scratch::new();
    assert!(!paths::renamed_root_already_populated(
        &scratch.path("missing")
    ));
    let populated = scratch.dir("populated");
    assert!(!paths::renamed_root_already_populated(&populated));
    fs::write(populated.join("anything.txt"), "x").unwrap();
    assert!(paths::renamed_root_already_populated(&populated));
    let marked = scratch.dir("marked");
    fs::write(marked.join(paths::RENAME_MARKER), "2026-07-14").unwrap();
    assert!(paths::renamed_root_already_populated(&marked));
}

#[test]
fn migrate_program_data_copies_once_and_leaves_the_source() {
    let scratch = Scratch::new();
    let legacy = scratch.dir("pd-legacy");
    fs::write(legacy.join("localhost-youtube-relay-ports.txt"), "51234").unwrap();
    let new_root = scratch.path("pd-new");
    paths::migrate_program_data(&legacy, &new_root, &mut quiet()).unwrap();
    assert_eq!(
        fs::read_to_string(new_root.join("localhost-youtube-relay-ports.txt")).unwrap(),
        "51234"
    );
    assert!(legacy.join("localhost-youtube-relay-ports.txt").is_file());
    fs::write(legacy.join("extra.txt"), "late").unwrap();
    paths::migrate_program_data(&legacy, &new_root, &mut quiet()).unwrap();
    assert!(!new_root.join("extra.txt").exists());
}

#[test]
fn migrate_local_app_state_moves_state_and_plants_the_marker() {
    let scratch = Scratch::new();
    let source = scratch.dir("localapp");
    fs::write(source.join("settings.json"), "{}").unwrap();
    fs::create_dir_all(source.join("logs")).unwrap();
    fs::write(source.join("logs").join("old.log"), "noise").unwrap();
    let low = scratch.path("locallow-legacy");
    paths::migrate_legacy_local_app_state(&source, &low, &mut quiet());
    assert_eq!(fs::read_to_string(low.join("settings.json")).unwrap(), "{}");
    assert!(!low.join("logs").exists());
    assert!(low.join(paths::LOCALAPP_MARKER).is_file());
    assert!(!source.exists());
}

#[test]
fn local_low_sits_beside_local() {
    let app_paths = paths::AppPaths::new(r"C:\Users\u\AppData\Local", r"C:\ProgramData");
    assert_eq!(
        app_paths.local_low(),
        PathBuf::from(r"C:\Users\u\AppData\LocalLow")
    );
}

#[test]
fn env_fallback_prefers_the_new_prefix() {
    let both = |key: &str| match key {
        "VRCRESOLVER_X" => Some("new".to_owned()),
        "WKVRCPROXY_X" => Some("old".to_owned()),
        _ => None,
    };
    assert_eq!(
        legacy::env_with_fallback_in("X", both).as_deref(),
        Some("new")
    );
    let old_only = |key: &str| (key == "WKVRCPROXY_X").then(|| "old-opt-out".to_owned());
    assert_eq!(
        legacy::env_with_fallback_in("X", old_only).as_deref(),
        Some("old-opt-out")
    );
    assert_eq!(legacy::env_with_fallback_in("X", |_| None), None);
}
