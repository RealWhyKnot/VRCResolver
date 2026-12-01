use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use vrcr_shared::console::{Component, Console};
use vrcr_shared::log::Log;
use vrcr_shared::logutil::{iso8601_utc, sanitize_for_console};
use vrcr_shared::tools::{self, OG_NAME, RealOperations, RestoreOutcome, TARGET_NAME};
use vrcr_shared::wrapper_identity::{self, WrapperKind};

pub const DEFAULT_TICK_DELAY: Duration = Duration::from_secs(3);
pub const MIN_REAPPLY_GAP: Duration = Duration::from_secs(3);
const PATCH_PREFIX: &str = "[patch] ";
const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_LOCK_VIOLATION: i32 = 33;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TickOutcome {
    None,
    Match,
    Locked,
    Reapplied,
    ReapplyFailed,
    BackupCreated,
    InitialStaged,
    Waiting,
    UnknownTarget,
    Settling,
    BackupLost,
    WrapperMissing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
}

struct ClassifyCache {
    path: PathBuf,
    stamp: Stamp,
    kind: WrapperKind,
}

struct TickState {
    restored: bool,
    paused: bool,
    last_patch: Option<Instant>,
    classify: Option<ClassifyCache>,
    previous: Option<Stamp>,
    incomplete_reported: Option<Stamp>,
    last_outcome: TickOutcome,
    lock_failures: u32,
}

pub struct PatchConfig {
    pub install_dir: PathBuf,
    pub vrc_tools_dir: Option<PathBuf>,
    pub state_dir: PathBuf,
    pub tick_delay: Duration,
}

pub struct PatchManager {
    wrapper: PathBuf,
    known_hashes: PathBuf,
    clean_exit_flag: PathBuf,
    halt_flag: PathBuf,
    tools_dir: Option<PathBuf>,
    tick_delay: Duration,
    console: Console,
    log: Log,
    alive: fn(u32) -> bool,
    started: AtomicBool,
    stop: Mutex<Option<mpsc::Sender<()>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    state: Mutex<TickState>,
}

fn stamp_of(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    meta.is_file().then_some(Stamp {
        len: meta.len(),
        modified: meta.modified().ok()?,
    })
}

fn kind_text(error: &io::Error) -> String {
    format!("{:?}", error.kind())
}

fn strip_prefix(message: &str) -> &str {
    message.strip_prefix(PATCH_PREFIX).unwrap_or(message)
}

pub fn is_target_in_use(path: &Path) -> bool {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    match options.open(path) {
        Ok(_) => false,
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
            ) =>
        {
            true
        }
        Err(error) => !matches!(
            error.kind(),
            io::ErrorKind::NotFound
                | io::ErrorKind::PermissionDenied
                | io::ErrorKind::InvalidInput
                | io::ErrorKind::InvalidFilename
                | io::ErrorKind::NotADirectory
        ),
    }
}

pub fn atomic_copy(source: &Path, destination: &Path) -> io::Result<()> {
    let mut temporary_directory = destination.as_os_str().to_owned();
    temporary_directory.push(format!(
        ".new-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let temporary_directory = PathBuf::from(temporary_directory);
    let result = fs::copy(source, &temporary_directory)
        .and_then(|_| fs::rename(&temporary_directory, destination));
    if result.is_err() && temporary_directory.exists() {
        let _ = fs::remove_file(&temporary_directory);
    }
    result
}

pub fn restore_ytdlp_in_tools(
    tools_dir: &Path,
    known_hashes: Option<&Path>,
    console: &Console,
    log: &Log,
) -> bool {
    let (outcome, detail) = tools::restore(tools_dir, known_hashes, &RealOperations);
    if outcome == RestoreOutcome::Failed {
        console.log_warn(Component::Patch, &format!("restore error: {detail}"));
        false
    } else {
        log.line(&format!("[patch] restore: {outcome:?} -- {detail}"));
        true
    }
}

pub fn vrc_process_state_line(running: &[(u32, Option<SystemTime>)]) -> String {
    let Some(&(first_pid, _)) = running.first() else {
        return "VRChat not detected -- patch will apply immediately.".to_owned();
    };
    let primary = running
        .iter()
        .filter_map(|&(pid, time)| time.map(|time| (pid, time)))
        .min_by_key(|&(_, time)| time);
    let (pid, started) = primary.map_or((first_pid, None), |(pid, time)| (pid, Some(time)));
    let started = started.map_or_else(
        || "<unknown>".to_owned(),
        |time| {
            let full = iso8601_utc(time);
            format!("{}Z", &full[..19])
        },
    );
    format!(
        "VRChat is currently running (PID {pid}, started {started}) -- patch will apply when yt-dlp.exe isn't actively in use."
    )
}

pub fn log_vrc_process_state(console: &Console) {
    let running: Vec<(u32, Option<SystemTime>)> = vrcr_shared::windows::list_processes()
        .into_iter()
        .filter(|process_information| {
            vrcr_shared::windows::process_stem(&process_information.executable)
                .eq_ignore_ascii_case("VRChat")
        })
        .map(|process_information| {
            (
                process_information.pid,
                vrcr_shared::windows::process_start_time(process_information.pid),
            )
        })
        .collect();
    console.log_write(Component::Patch, &vrc_process_state_line(&running));
    if !running.is_empty() {
        console.event(vrcr_shared::console::Notice::VrchatOpen);
    }
}

impl PatchManager {
    pub fn new(config: PatchConfig, console: Console, log: Log) -> PatchManager {
        let _ = fs::create_dir_all(&config.state_dir);
        PatchManager {
            wrapper: config.install_dir.join("tools").join(TARGET_NAME),
            known_hashes: config.install_dir.join("data").join("wrapper_hashes.txt"),
            clean_exit_flag: config.state_dir.join("clean_exit.flag"),
            halt_flag: config.state_dir.join("halt.flag"),
            tools_dir: config.vrc_tools_dir,
            tick_delay: config.tick_delay,
            console,
            log,
            alive: vrcr_shared::windows::process_alive,
            started: AtomicBool::new(false),
            stop: Mutex::new(None),
            worker: Mutex::new(None),
            state: Mutex::new(TickState {
                restored: false,
                paused: false,
                last_patch: None,
                classify: None,
                previous: None,
                incomplete_reported: None,
                last_outcome: TickOutcome::None,
                lock_failures: 0,
            }),
        }
    }

    pub fn vrc_tools_dir(&self) -> Option<&Path> {
        self.tools_dir.as_deref()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TickState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn classify(&self, state: &mut TickState, path: &Path) -> WrapperKind {
        let stamp = stamp_of(path);
        if let (Some(stamp), Some(classify_cache)) = (stamp, state.classify.as_ref())
            && classify_cache.path == path
            && classify_cache.stamp == stamp
        {
            return classify_cache.kind;
        }
        let kind = wrapper_identity::classify(path, Some(&self.known_hashes));
        if let Some(stamp) = stamp {
            state.classify = Some(ClassifyCache {
                path: path.to_path_buf(),
                stamp,
                kind,
            });
        }
        kind
    }

    pub fn recover_from_unclean_shutdown(&self) {
        let mut state = self.lock();
        if state.restored {
            return;
        }
        if let Some(dir) = &self.tools_dir {
            tools::sweep(dir, &self.log, &self.alive);
        }
        if self.clean_exit_flag.exists() {
            let _ = fs::remove_file(&self.clean_exit_flag);
            return;
        }
        let Some(dir) = self.tools_dir.as_deref().filter(|path| path.is_dir()) else {
            return;
        };
        let target = dir.join(TARGET_NAME);
        if dir.join(OG_NAME).is_file() {
            self.console.log_write(
                Component::Patch,
                "Recovery: the last run was stopped before it could clean up. Restoring VRChat's yt-dlp from yt-dlp-og.exe.",
            );
            restore_ytdlp_in_tools(dir, None, &self.console, &self.log);
            return;
        }
        if target.is_file() && self.classify(&mut state, &target) == WrapperKind::Ours {
            self.console.log_warn(
                Component::Patch,
                "Recovery: previous run exited uncleanly and left our wrapper in Tools with no backup -- removing it. VRChat will re-download its yt-dlp on next session.",
            );
            restore_ytdlp_in_tools(dir, Some(&self.known_hashes), &self.console, &self.log);
        }
        drop(state);
    }

    pub fn start(self: &Arc<Self>) -> bool {
        if self.started.swap(true, Ordering::AcqRel) {
            return true;
        }
        let refuse = |message: &str, sentence: &str| {
            self.console
                .notice(vrcr_shared::console::Color::Red, sentence);
            self.console.log_error(Component::Patch, message);
            self.started.store(false, Ordering::Release);
            false
        };
        let Some(dir) = self.tools_dir.as_deref() else {
            return refuse(
                "Cannot apply patch -- VRChat Tools folder not found. Launch VRChat once first, then re-run.",
                "VRCResolver couldn't find VRChat's video player. Open VRChat once, then open VRCResolver again.",
            );
        };
        if !self.wrapper.is_file() {
            return refuse(
                "Cannot apply patch -- patched yt-dlp.exe is missing from this install. Reinstall vrcresolver.",
                "A file VRCResolver needs is missing. Reinstall VRCResolver.",
            );
        }
        if !dir.join(TARGET_NAME).is_file() && !dir.join(OG_NAME).is_file() {
            return refuse(
                "Cannot apply patch -- VRChat hasn't shipped its own yt-dlp.exe yet, and we have no original to preserve as fallback. Launch VRChat once first, then re-run.",
                "VRChat hasn't downloaded its video player yet. Open VRChat once, then open VRCResolver again.",
            );
        }
        if self.halt_flag.exists() {
            let _ = fs::remove_file(&self.halt_flag);
        }
        if self.lock().restored {
            return true;
        }
        let (sender, receiver) = mpsc::channel::<()>();
        *self
            .stop
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sender);
        let weak: Weak<Self> = Arc::downgrade(self);
        let delay = self.tick_delay;
        let handle = thread::Builder::new()
            .name("patch-watchdog".to_owned())
            .spawn(move || {
                loop {
                    let Some(me) = weak.upgrade() else { return };
                    if me.lock().restored {
                        return;
                    }
                    me.tick_once();
                    drop(me);
                    match receiver.recv_timeout(delay) {
                        Err(RecvTimeoutError::Timeout) => {}
                        Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            })
            .ok();
        *self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = handle;
        true
    }

    fn cancel(&self) {
        drop(
            self.stop
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take(),
        );
    }

    pub fn restore_now(&self, reason: &str) -> bool {
        self.cancel();
        let mut state = self.lock();
        state.restored = true;
        let (outcome, detail) = match self.tools_dir.as_deref() {
            None => (
                RestoreOutcome::NothingToDo,
                "VRChat Tools folder not known".to_owned(),
            ),
            Some(dir) => {
                let result = tools::restore(dir, None, &RealOperations);
                tools::sweep(dir, &self.log, &self.alive);
                result
            }
        };
        let line = format!("restore ({reason}): {outcome:?} {detail}");
        if outcome == RestoreOutcome::Failed {
            self.console.log_warn(Component::Patch, &line);
            return false;
        }
        let flag = self.write_clean_exit_flag();
        self.log.line(&format!("[patch] {line} flag={flag}"));
        drop(state);
        true
    }

    fn write_clean_exit_flag(&self) -> String {
        match fs::write(&self.clean_exit_flag, iso8601_utc(SystemTime::now())) {
            Ok(()) => "written".to_owned(),
            Err(error) => format!("failed ({})", kind_text(&error)),
        }
    }

    pub fn tick_once(&self) {
        let mut state = self.lock();
        if state.restored || state.paused {
            return;
        }
        self.tick_core(&mut state, false);
        drop(state);
    }

    pub fn wrapper_missing(&self) -> bool {
        let Some(dir) = self.tools_dir.as_deref() else {
            return false;
        };
        let target = dir.join(TARGET_NAME);
        let mut state = self.lock();
        let missing = !state.restored
            && !state.paused
            && match fs::metadata(&target) {
                Ok(meta) => {
                    meta.is_file()
                        && self.classify(&mut state, &target) == WrapperKind::VrcBundledYtDlp
                }
                Err(error) => error.kind() == io::ErrorKind::NotFound,
            };
        drop(state);
        missing
    }

    pub fn repair_wrapper(&self) -> Option<bool> {
        let target = self.tools_dir.as_ref()?.join(TARGET_NAME);
        let mut state = self.lock();
        let fixed = if state.restored {
            None
        } else if state.paused || self.classify(&mut state, &target) == WrapperKind::Ours {
            Some(false)
        } else {
            self.tick_core(&mut state, true);
            (self.classify(&mut state, &target) == WrapperKind::Ours).then_some(true)
        };
        drop(state);
        fixed
    }
}

impl Drop for PatchManager {
    fn drop(&mut self) {
        self.cancel();
        let worker = self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = worker
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

mod patching;
mod vrchat;

pub use vrchat::{PatchSession, VRCHAT_EXIT};
