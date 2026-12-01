mod fixtures;

use std::cell::Cell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use vrcr_shared::log::Log;
use vrcr_shared::tools::{self, RealOperations, RestoreOperations, RestoreOutcome};
use vrcr_shared::wrapper_identity;

struct Dir(TempDir);

impl Dir {
    fn new() -> Dir {
        Dir(TempDir::new().unwrap_or_else(|error| panic!("{error}")))
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
    fn target(&self) -> PathBuf {
        self.path().join("yt-dlp.exe")
    }
    fn og(&self) -> PathBuf {
        self.path().join("yt-dlp-og.exe")
    }
    fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path().join(name);
        fs::write(&path, bytes).unwrap_or_else(|error| panic!("{error}"));
        path
    }
    fn files(&self) -> Vec<String> {
        self.entries(|path| path.is_file())
    }
    fn dirs(&self) -> Vec<String> {
        self.entries(|path| path.is_dir())
    }
    fn entries(&self, keep: impl Fn(&Path) -> bool) -> Vec<String> {
        let mut output: Vec<String> = fs::read_dir(self.path())
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| keep(path))
            .filter_map(|path| {
                path.file_name()
                    .map(|text| text.to_string_lossy().into_owned())
            })
            .collect();
        output.sort();
        output
    }
    fn stales(&self) -> usize {
        self.files()
            .iter()
            .filter(|name| name.contains(".stale-"))
            .count()
    }
}

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("{error}"))
}

struct FakeOperations<'a> {
    calls: Cell<u32>,
    on_move: &'a dyn Fn(u32, &Path, &Path, bool) -> io::Result<()>,
    unhashable: Option<&'a str>,
}

impl<'a> FakeOperations<'a> {
    fn moving(
        on_move: &'a dyn Fn(u32, &Path, &Path, bool) -> io::Result<()>,
    ) -> FakeOperations<'a> {
        FakeOperations {
            calls: Cell::new(0),
            on_move,
            unhashable: None,
        }
    }
}

impl RestoreOperations for FakeOperations<'_> {
    fn move_file(&self, from: &Path, to: &Path, overwrite: bool) -> io::Result<()> {
        self.calls.set(self.calls.get() + 1);
        (self.on_move)(self.calls.get(), from, to, overwrite)
    }
    fn hash(&self, path: &Path) -> Option<String> {
        let name = path
            .file_name()
            .map(|text| text.to_string_lossy().into_owned());
        if name.as_deref() == self.unhashable {
            return None;
        }
        wrapper_identity::sha256_hex(path)
    }
}

fn real(from: &Path, to: &Path, overwrite: bool) -> io::Result<()> {
    tools::move_file(from, to, overwrite)
}

fn restore(dir: &Dir, operations: &dyn RestoreOperations) -> (RestoreOutcome, String) {
    tools::restore(dir.path(), None, operations)
}

#[cfg(windows)]
#[test]
fn restore_moves_a_running_wrapper_aside() {
    use std::os::windows::process::CommandExt as _;

    let dir = Dir::new();
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    fs::copy(Path::new(&system).join(r"System32\PING.EXE"), dir.target())
        .unwrap_or_else(|error| panic!("{error}"));
    let og = fixtures::bundled(1);
    dir.put("yt-dlp-og.exe", &og);
    let mut child = std::process::Command::new(dir.target())
        .args(["-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .unwrap_or_else(|error| panic!("{error}"));

    let (outcome, detail) = restore(&dir, &RealOperations);
    let still_running = child.try_wait().ok().flatten().is_none();
    let _ = child.kill();
    let _ = child.wait();

    assert_eq!(outcome, RestoreOutcome::Restored, "{detail}");
    assert_ne!(detail, "");
    assert_eq!(read(&dir.target()), og);
    assert!(!dir.og().exists());
    assert_eq!(dir.stales(), 1);
    assert!(still_running);
}

#[test]
fn restore_keeps_a_newer_vrchat_binary() {
    let dir = Dir::new();
    let newer = fixtures::complete_bundled(1);
    dir.put("yt-dlp.exe", &newer);
    dir.put("yt-dlp-og.exe", &fixtures::complete_bundled(2));

    let (outcome, detail) = restore(&dir, &RealOperations);

    assert_eq!(outcome, RestoreOutcome::KeptNewerVrchatBinary);
    assert_ne!(detail, "");
    assert_eq!(read(&dir.target()), newer);
    assert_eq!(dir.files(), ["yt-dlp.exe"]);
}

#[test]
fn restore_moves_the_og_over_a_vrchat_binary_that_is_not_complete() {
    let dir = Dir::new();
    dir.put(
        "yt-dlp.exe",
        &fixtures::cut(fixtures::complete_bundled(1), 100),
    );
    let og = fixtures::complete_bundled(2);
    dir.put("yt-dlp-og.exe", &og);

    let (outcome, _) = restore(&dir, &RealOperations);

    assert_eq!(outcome, RestoreOutcome::Restored);
    assert_eq!(read(&dir.target()), og);
    assert_eq!(dir.files(), ["yt-dlp.exe"]);
}

#[test]
fn restore_moves_the_og_over_a_vrchat_binary_when_a_hash_fails() {
    for unhashable in ["yt-dlp.exe", "yt-dlp-og.exe"] {
        let dir = Dir::new();
        dir.put("yt-dlp.exe", &fixtures::complete_bundled(1));
        let og = fixtures::complete_bundled(2);
        dir.put("yt-dlp-og.exe", &og);
        let operations = FakeOperations {
            calls: Cell::new(0),
            on_move: &|_, from, to, overwrite| real(from, to, overwrite),
            unhashable: Some(unhashable),
        };

        let (outcome, _) = restore(&dir, &operations);

        assert_eq!(outcome, RestoreOutcome::Restored, "{unhashable}");
        assert_eq!(read(&dir.target()), og);
        assert_eq!(dir.files(), ["yt-dlp.exe"]);
    }
}

#[test]
fn restore_never_destroys_the_target_when_the_og_vanishes() {
    let dir = Dir::new();
    let original = fixtures::wrapper();
    dir.put("yt-dlp.exe", &original);
    dir.put("yt-dlp-og.exe", &fixtures::bundled(1));
    let operations = FakeOperations::moving(&|count, _, _, _| {
        Err(io::Error::from(if count == 1 {
            io::ErrorKind::PermissionDenied
        } else {
            io::ErrorKind::NotFound
        }))
    });

    let (outcome, detail) = restore(&dir, &operations);

    assert_eq!(outcome, RestoreOutcome::Failed);
    assert_ne!(detail, "");
    assert_eq!(read(&dir.target()), original);
    assert_eq!(dir.stales(), 0);
}

#[test]
fn restore_leaves_the_target_alone_when_the_og_is_gone_after_the_first_move_fails() {
    let dir = Dir::new();
    let original = fixtures::wrapper();
    dir.put("yt-dlp.exe", &original);
    dir.put("yt-dlp-og.exe", &fixtures::bundled(1));
    let operations = FakeOperations::moving(&|_, from, _, _| {
        let _ = fs::remove_file(from);
        Err(io::Error::from(io::ErrorKind::PermissionDenied))
    });

    let (outcome, _) = restore(&dir, &operations);

    assert_eq!(outcome, RestoreOutcome::Failed);
    assert_eq!(operations.calls.get(), 1);
    assert_eq!(dir.files(), ["yt-dlp.exe"]);
    assert_eq!(read(&dir.target()), original);
}

#[test]
fn restore_puts_the_target_back_when_the_og_cannot_move_in_after_the_stale_step() {
    let dir = Dir::new();
    let original = fixtures::wrapper();
    dir.put("yt-dlp.exe", &original);
    let og = fixtures::bundled(1);
    dir.put("yt-dlp-og.exe", &og);
    let operations =
        FakeOperations::moving(&|_, _, _, _| Err(io::Error::from(io::ErrorKind::PermissionDenied)));

    let (outcome, detail) = restore(&dir, &operations);

    assert_eq!(outcome, RestoreOutcome::Failed);
    assert!(detail.contains("put back"), "{detail}");
    assert_eq!(read(&dir.target()), original);
    assert_eq!(read(&dir.og()), og);
    assert_eq!(dir.stales(), 0);
}

#[test]
fn restore_without_og_removes_our_wrapper() {
    let dir = Dir::new();
    dir.put("yt-dlp.exe", &fixtures::wrapper());

    let (outcome, detail) = restore(&dir, &RealOperations);

    assert_eq!(outcome, RestoreOutcome::RemovedOrphanWrapper);
    assert_ne!(detail, "");
    assert_eq!(dir.files(), <[std::string::String; 0]>::default());
}

#[test]
fn restore_without_og_leaves_a_target_that_is_not_ours() {
    let dir = Dir::new();
    let vrc = fixtures::bundled(1);
    dir.put("yt-dlp.exe", &vrc);

    let (outcome, _) = restore(&dir, &RealOperations);

    assert_eq!(outcome, RestoreOutcome::NothingToDo);
    assert_eq!(read(&dir.target()), vrc);
}

#[test]
fn restore_with_nothing_in_tools_has_nothing_to_do() {
    let dir = Dir::new();
    assert_eq!(
        restore(&dir, &RealOperations).0,
        RestoreOutcome::NothingToDo
    );
    assert_eq!(dir.files(), <[std::string::String; 0]>::default());
}

#[test]
fn restore_with_only_the_og_moves_it_into_place() {
    let dir = Dir::new();
    let og = fixtures::bundled(1);
    dir.put("yt-dlp-og.exe", &og);

    let (outcome, detail) = restore(&dir, &RealOperations);

    assert_eq!(outcome, RestoreOutcome::Restored);
    assert_ne!(detail, "");
    assert_eq!(read(&dir.target()), og);
    assert_eq!(dir.files(), ["yt-dlp.exe"]);
}

#[test]
fn restore_replaces_an_idle_wrapper_without_leaving_a_stale() {
    let dir = Dir::new();
    dir.put("yt-dlp.exe", &fixtures::wrapper());
    let og = fixtures::bundled(1);
    dir.put("yt-dlp-og.exe", &og);

    assert_eq!(restore(&dir, &RealOperations).0, RestoreOutcome::Restored);
    assert_eq!(read(&dir.target()), og);
    assert_eq!(dir.files(), ["yt-dlp.exe"]);
}

#[test]
fn restore_replaces_a_vrchat_binary_that_matches_the_og() {
    let dir = Dir::new();
    let same = fixtures::bundled(1);
    dir.put("yt-dlp.exe", &same);
    dir.put("yt-dlp-og.exe", &same);

    assert_eq!(restore(&dir, &RealOperations).0, RestoreOutcome::Restored);
    assert_eq!(read(&dir.target()), same);
    assert_eq!(dir.files(), ["yt-dlp.exe"]);
}

#[test]
fn restore_fails_for_a_missing_directory() {
    let dir = Dir::new();
    let (outcome, detail) =
        tools::restore(&dir.path().join("does-not-exist"), None, &RealOperations);
    assert_eq!(outcome, RestoreOutcome::Failed);
    assert_ne!(detail, "");
}

#[test]
fn restore_details_never_carry_a_full_path() {
    let tools_dir = Dir::new();
    tools_dir.put("yt-dlp.exe", &fixtures::wrapper());
    tools_dir.put("yt-dlp-og.exe", &fixtures::bundled(1));
    let dir = tools_dir.path().display().to_string();
    let fail =
        |_: u32, _: &Path, _: &Path, _: bool| Err(io::Error::other(format!("simulated at {dir}")));
    let operations = FakeOperations::moving(&fail);

    let (_, detail) = restore(&tools_dir, &operations);

    assert!(!detail.contains(&dir), "{detail}");
    assert!(!detail.contains(&std::env::temp_dir().display().to_string()));
    assert!(detail.bytes().all(|byte| (0x20..0x7F).contains(&byte)));
}

#[test]
fn move_file_without_overwrite_refuses_an_existing_target() {
    let dir = Dir::new();
    let source = dir.put("a", b"a");
    let target = dir.put("b", b"b");
    let err = tools::move_file(&source, &target, false)
        .err()
        .map(|error| error.kind());
    assert_eq!(err, Some(io::ErrorKind::AlreadyExists));
    assert_eq!(read(&target), b"b");
    tools::move_file(&source, &target, true).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(read(&target), b"a");
}

fn sweep(dir: &Dir) {
    tools::sweep(
        dir.path(),
        &Log::disabled(),
        &vrcr_shared::windows::process_alive,
    );
}

#[test]
fn sweep_deletes_known_sidecars_and_leaves_everything_else() {
    let dir = Dir::new();
    for name in [
        "yt-dlp.exe.new-ab12cd34",
        "yt-dlp.exe.stale-20260503120000123",
        "yt-dlp-og.exe.new-ef56gh78",
        "yt-dlp-og.exe.stale-20260503120000456",
        "yt-dlp.exe",
        "yt-dlp-og.exe",
        "yt-dlp.exe.bak",
        "yt-dlp.exe.config",
        "yt-dlp.exe.log",
        "yt-dlp-patched.exe.new-xyz123ab",
        "ytdlp.exe.new-ab12cd34",
        "README.txt",
        "VRChat.log",
    ] {
        dir.put(name, b"");
    }

    sweep(&dir);

    assert_eq!(
        dir.files(),
        [
            "README.txt",
            "VRChat.log",
            "yt-dlp-og.exe",
            "yt-dlp-patched.exe.new-xyz123ab",
            "yt-dlp.exe",
            "yt-dlp.exe.bak",
            "yt-dlp.exe.config",
            "yt-dlp.exe.log",
            "ytdlp.exe.new-ab12cd34",
        ]
    );
}

#[test]
fn sweep_handles_missing_directory_silently() {
    let dir = Dir::new();
    tools::sweep(
        &dir.path().join("does-not-exist"),
        &Log::disabled(),
        &|_| true,
    );
    tools::sweep(Path::new(""), &Log::disabled(), &|_| true);
}

#[test]
fn sweep_is_case_insensitive() {
    let dir = Dir::new();
    dir.put("YT-DLP.EXE.NEW-ABCD1234", b"");
    dir.put("yt-dlp.EXE.STALE-20260503", b"");
    sweep(&dir);
    assert_eq!(dir.files(), <[std::string::String; 0]>::default());
}

#[test]
fn sweep_deletes_legacy_yt_dlp_wrapper_log() {
    let dir = Dir::new();
    dir.put("yt-dlp-wrapper.log", b"");
    dir.put("yt-dlp-wrapper.log.bak", b"");
    dir.put("yt-dlp.exe", b"");
    sweep(&dir);
    assert_eq!(dir.files(), ["yt-dlp-wrapper.log.bak", "yt-dlp.exe"]);
}

#[test]
fn sweep_deletes_pyinstaller_temporary_directories_whose_owning_process_is_gone() {
    let dir = Dir::new();
    let mine = format!("_MEI{}", std::process::id());
    for name in [
        "_MEI999999998",
        mine.as_str(),
        "_MEInotapid",
        "_MEI",
        "notes",
    ] {
        fs::create_dir(dir.path().join(name)).unwrap_or_else(|error| panic!("{error}"));
        fs::write(dir.path().join(name).join("python313.dll"), b"")
            .unwrap_or_else(|error| panic!("{error}"));
    }
    dir.put("yt-dlp.exe", b"");

    sweep(&dir);

    let mut expected = vec![
        "_MEI".to_owned(),
        mine,
        "_MEInotapid".to_owned(),
        "notes".to_owned(),
    ];
    expected.sort();
    assert_eq!(dir.dirs(), expected);
    assert_eq!(dir.files(), ["yt-dlp.exe"]);
}

#[test]
fn pyinstaller_temporary_names_parse_only_short_digit_runs() {
    assert_eq!(tools::pyinstaller_temporary_pid("_MEI1234"), Some(1234));
    assert_eq!(tools::pyinstaller_temporary_pid("_mei7"), Some(7));
    assert_eq!(tools::pyinstaller_temporary_pid("_MEI"), None);
    assert_eq!(tools::pyinstaller_temporary_pid("_MEI1234567890"), None);
    assert_eq!(tools::pyinstaller_temporary_pid("_MEI12a"), None);
    assert_eq!(tools::pyinstaller_temporary_pid("x_MEI12"), None);
}

#[test]
fn sweep_restores_a_bundled_stale_when_target_and_og_are_missing() {
    let dir = Dir::new();
    let bundled = fixtures::bundled(1);
    dir.put("yt-dlp.exe.stale-20261011120000", &bundled);
    let log_path = dir
        .path()
        .join("..")
        .join(format!("sweep-{}.log", std::process::id()));
    let log = Log::to_file(&log_path);

    tools::sweep(dir.path(), &log, &|_| false);
    log.close();
    let logged = fs::read_to_string(&log_path).unwrap_or_default();
    let _ = fs::remove_file(&log_path);

    assert_eq!(dir.files(), ["yt-dlp.exe"]);
    assert_eq!(read(&dir.target()), bundled);
    assert!(logged.contains(
        "[patch] sweep: put VRChat's yt-dlp.exe back from yt-dlp.exe.stale-20261011120000"
    ));
}

#[test]
fn sweep_restores_only_the_newest_bundled_stale_and_deletes_the_rest() {
    let dir = Dir::new();
    dir.put("yt-dlp.exe.stale-20261010090000", &fixtures::bundled(1));
    let newer = fixtures::bundled(2);
    dir.put("yt-dlp.exe.stale-20261011120000", &newer);
    dir.put("yt-dlp.exe.new-ab12cd34", &fixtures::wrapper());
    sweep(&dir);
    assert_eq!(dir.files(), ["yt-dlp.exe"]);
    assert_eq!(read(&dir.target()), newer);
}

#[test]
fn sweep_still_deletes_a_wrapper_stale() {
    let dir = Dir::new();
    dir.put("yt-dlp.exe.stale-20261011120000", &fixtures::wrapper());
    sweep(&dir);
    assert_eq!(dir.files(), <[std::string::String; 0]>::default());
}

#[test]
fn sweep_does_not_restore_a_bundled_stale_over_an_existing_target() {
    let dir = Dir::new();
    let target = fixtures::bundled(1);
    dir.put("yt-dlp.exe", &target);
    dir.put("yt-dlp.exe.stale-20261011120000", &fixtures::bundled(2));
    sweep(&dir);
    assert_eq!(dir.files(), ["yt-dlp.exe"]);
    assert_eq!(read(&dir.target()), target);
}

#[test]
fn sweep_does_not_restore_a_bundled_stale_while_the_og_exists() {
    let dir = Dir::new();
    let og = fixtures::bundled(1);
    dir.put("yt-dlp-og.exe", &og);
    dir.put("yt-dlp.exe.stale-20261011120000", &fixtures::bundled(2));
    sweep(&dir);
    assert_eq!(dir.files(), ["yt-dlp-og.exe"]);
    assert_eq!(read(&dir.og()), og);
}

#[test]
fn sweep_legacy_install_tools_removes_only_the_fallback_files() {
    let dir = Dir::new();
    fs::create_dir(dir.path().join("tools")).unwrap_or_else(|error| panic!("{error}"));
    for name in [
        "yt-dlp-og-fallback.exe",
        "yt-dlp-og-fallback.version.txt",
        "keep.txt",
    ] {
        fs::write(dir.path().join("tools").join(name), b"")
            .unwrap_or_else(|error| panic!("{error}"));
    }
    tools::sweep_legacy_install_tools(dir.path());
    let left: Vec<String> = fs::read_dir(dir.path().join("tools"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["keep.txt"]);
}
