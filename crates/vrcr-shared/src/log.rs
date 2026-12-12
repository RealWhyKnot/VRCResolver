use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::logutil::UtcStamp;

pub const MAX_BYTES: u64 = 10 * 1024 * 1024;
pub const RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);
pub const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct Log {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    last_write_ms: AtomicU64,
    development_console: AtomicBool,
}

const MAX_SCRATCH_CAPACITY: usize = 64 * 1024;

#[derive(Default)]
struct State {
    writer: Option<File>,
    written: u64,
    dir: Option<PathBuf>,
    component: String,
    scratch: String,
}

impl Log {
    pub fn disabled() -> Log {
        Log::default()
    }

    pub fn install(dir: &Path, component: &str) -> Log {
        let log = Log::default();
        {
            let mut state = log.state();
            state.component = component.to_owned();
            if fs::create_dir_all(dir).is_ok() {
                state.dir = Some(dir.to_path_buf());
                prune(dir, component, SystemTime::now());
                open_new(&mut state);
                drop(state);
            }
        }
        log
    }

    pub fn to_file(path: &Path) -> Log {
        let log = Log::default();
        if let Ok(file) = OpenOptions::new().create(true).append(true).open(path) {
            let mut state = log.state();
            state.written = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            state.writer = Some(file);
            state.component = "test".to_owned();
        }
        log
    }

    pub fn is_enabled(&self) -> bool {
        self.state().writer.is_some()
    }

    pub fn current_path(&self) -> Option<PathBuf> {
        let state = self.state();
        let dir = state.dir.as_ref()?;
        newest(dir, &state.component)
    }

    pub fn set_development_console(&self, on: bool) {
        self.inner.development_console.store(on, Ordering::Relaxed);
    }

    pub fn development_console(&self) -> bool {
        self.inner.development_console.load(Ordering::Relaxed)
    }

    pub fn last_write(&self) -> Option<SystemTime> {
        match self.inner.last_write_ms.load(Ordering::Relaxed) {
            0 => None,
            ms => Some(UNIX_EPOCH + Duration::from_millis(ms)),
        }
    }

    pub fn line(&self, text: &str) {
        let now = SystemTime::now();
        let ms = now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis());
        self.inner
            .last_write_ms
            .store(u64::try_from(ms).unwrap_or(u64::MAX), Ordering::Relaxed);
        write_line(&mut self.state(), now, text);
    }

    pub fn close(&self) {
        let mut state = self.state();
        if let Some(file) = state.writer.as_mut() {
            let _ = file.flush();
        }
        state.writer = None;
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn write_line(state: &mut State, now: SystemTime, text: &str) {
    let Some(file) = state.writer.as_mut() else {
        return;
    };
    let stamp = UtcStamp::at(now);
    let scratch = &mut state.scratch;
    scratch.clear();
    let _ = write!(
        scratch,
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z ",
        stamp.year, stamp.month, stamp.day, stamp.hour, stamp.minute, stamp.second, stamp.millis
    );
    crate::logutil::write_sanitized_for_console(scratch, text, usize::MAX);
    scratch.push('\n');
    let wrote = file.write_all(scratch.as_bytes()).is_ok();
    let record_len = scratch.len();
    if scratch.capacity() > MAX_SCRATCH_CAPACITY {
        *scratch = String::new();
    }
    if !wrote {
        return;
    }
    state.written += u64::try_from(record_len).expect("record length fits the byte counter");
    if state.written >= MAX_BYTES && state.dir.is_some() {
        open_new(state);
    }
}

fn open_new(state: &mut State) {
    state.writer = None;
    state.written = 0;
    let Some(dir) = state.dir.clone() else {
        return;
    };
    let now = SystemTime::now();
    prune(&dir, &state.component, now);
    let name = format!("{}-{}.log", state.component, UtcStamp::at(now).file_stamp());
    state.writer = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(name))
        .ok();
}

fn is_component_log(name: &str, component: &str) -> bool {
    name.len() > component.len() + 5
        && name.starts_with(component)
        && name.as_bytes()[component.len()] == b'-'
        && name.ends_with(".log")
}

pub fn prune(dir: &Path, component: &str, now: SystemTime) {
    prune_within(dir, component, now, MAX_TOTAL_BYTES - MAX_BYTES);
}

pub fn prune_within(dir: &Path, component: &str, now: SystemTime, budget: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let cutoff = now.checked_sub(RETENTION).unwrap_or(UNIX_EPOCH);
    let mut kept: Vec<(PathBuf, u64)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !is_component_log(&name.to_string_lossy(), component) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.modified().is_ok_and(|time| time < cutoff) {
            let _ = fs::remove_file(entry.path());
        } else {
            kept.push((entry.path(), meta.len()));
        }
    }
    kept.sort_by(|first, right| right.0.cmp(&first.0));
    let mut total = 0u64;
    for (path, len) in kept {
        total = total.saturating_add(len);
        if total > budget {
            let _ = fs::remove_file(path);
        }
    }
}

fn newest(dir: &Path, component: &str) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|entry| is_component_log(&entry.file_name().to_string_lossy(), component))
        .map(|entry| entry.path())
        .max()
}
