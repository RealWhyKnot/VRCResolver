use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use vrcr_shared::paths::AppPaths;

use super::*;

#[derive(Default)]
pub(super) struct Tail {
    pub(super) offset: u64,
    pub(super) partial: Vec<u8>,
    pub(super) untrusted_urls: UntrustedUrlState,
}

pub fn default_vrchat_dir() -> PathBuf {
    AppPaths::from_env()
        .local_low()
        .join("VRChat")
        .join("VRChat")
}

pub fn should_rescan_directory(has_current_file: bool, ms_since_last_scan: i64) -> bool {
    !has_current_file || !(0..DIRECTORY_RESCAN_INTERVAL_MS).contains(&ms_since_last_scan)
}

pub fn initial_read_offset_for_new_file(file_length: u64, first_file: bool) -> u64 {
    if first_file { file_length } else { 0 }
}

const MAX_RETAINED_READ_BUFFER: usize = 256 * 1024;

fn is_log_file(name: &str) -> bool {
    const PREFIX: &str = "output_log";
    const SUFFIX: &str = ".txt";
    name.len() >= PREFIX.len() + SUFFIX.len()
        && name.is_char_boundary(PREFIX.len())
        && name[..PREFIX.len()].eq_ignore_ascii_case(PREFIX)
        && name.is_char_boundary(name.len() - SUFFIX.len())
        && name[name.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX)
}

fn find_latest_log_file(dir: &Path) -> Option<(PathBuf, u64)> {
    let mut best: Option<(SystemTime, PathBuf, u64)> = None;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        if !entry.file_name().to_str().is_some_and(is_log_file) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(time, _, _)| modified > *time) {
            best = Some((modified, entry.path(), metadata.len()));
        }
    }
    best.map(|(_, path, len)| (path, len))
}

impl VrcLogMonitor {
    pub fn poll_once(&mut self, now: SystemTime) {
        if self.setup_hint.checked.is_some() {
            let _ = self.setup_hint_due(now);
        }
        self.refresh_wrapper_hint();
        let since = self.last_scan.map_or(i64::MAX, |time| {
            now.duration_since(time).map_or(-1, |duration| {
                i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
            })
        });
        let current_metadata = || {
            self.current.as_ref().and_then(|path| {
                fs::metadata(path)
                    .ok()
                    .filter(|metadata| metadata.is_file())
                    .map(|metadata| (path.clone(), metadata.len()))
            })
        };
        let latest = if should_rescan_directory(self.current.is_some(), since) {
            self.last_scan = Some(now);
            find_latest_log_file(&self.vrchat_dir)
        } else if let Some(found) = current_metadata() {
            Some(found)
        } else {
            self.last_scan = Some(now);
            find_latest_log_file(&self.vrchat_dir)
        };
        let Some((path, len)) = latest else { return };
        if self.current.as_ref() != Some(&path) {
            self.switch_to(path.clone(), len, now);
        }
        let offset = self.tails.get(&path).map_or(0, |tail| tail.offset);
        if len > offset {
            let mut buffer = std::mem::take(&mut self.read_buffer);
            buffer.clear();
            if read_from_into(&path, offset, &mut buffer) {
                if let Some(tail) = self.tails.get_mut(&path) {
                    tail.offset =
                        offset + u64::try_from(buffer.len()).expect("length fits the byte counter");
                }
                let content = if offset == 0 {
                    buffer.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&buffer)
                } else {
                    &buffer[..]
                };
                self.process_bytes(content, now);
            }
            if buffer.capacity() > MAX_RETAINED_READ_BUFFER {
                buffer = Vec::new();
            }
            self.read_buffer = buffer;
        } else if len < offset {
            if let Some(tail) = self.tails.get_mut(&path) {
                *tail = Tail::default();
            }
            self.partial.clear();
            self.untrusted_urls = UntrustedUrlState::default();
        }
    }

    fn switch_to(&mut self, path: PathBuf, len: u64, now: SystemTime) {
        let first_file = self.current.is_none();
        if let Some(old) = self.current.take()
            && let Some(tail) = self.tails.get_mut(&old)
        {
            tail.partial = std::mem::take(&mut self.partial);
            tail.untrusted_urls = self.untrusted_urls;
        }
        let seen_before = self.tails.contains_key(&path);
        let tail = self.tails.entry(path.clone()).or_insert_with(|| {
            let offset = initial_read_offset_for_new_file(len, first_file);
            Tail::from_log(&path, offset)
        });
        self.partial = std::mem::take(&mut tail.partial);
        self.untrusted_urls = tail.untrusted_urls;
        self.current = Some(path);
        self.audio_missing = false;
        if !seen_before && !first_file {
            self.stop_watching("new_session", now);
            self.has_playback_path = false;
            self.player_error = None;
            self.forget_player_routes();
            if let Some(on_new_session) = &self.dependencies.on_new_session {
                on_new_session();
            }
        }
    }

    pub fn process_text(&mut self, content: &str, now: SystemTime) {
        self.process_bytes(content.as_bytes(), now);
    }

    pub fn process_bytes(&mut self, content: &[u8], now: SystemTime) {
        if self.partial.is_empty() {
            let Some(last_newline) = memchr::memrchr(b'\n', content) else {
                self.partial.extend_from_slice(content);
                return;
            };
            self.partial.extend_from_slice(&content[last_newline + 1..]);
            self.process_complete_lines(&content[..last_newline], now);
            return;
        }
        let mut pending = std::mem::take(&mut self.partial);
        pending.extend_from_slice(content);
        let Some(last_newline) = memchr::memrchr(b'\n', &pending) else {
            self.partial = pending;
            return;
        };
        self.partial.extend_from_slice(&pending[last_newline + 1..]);
        self.process_complete_lines(&pending[..last_newline], now);
    }

    fn process_complete_lines(&mut self, lines: &[u8], now: SystemTime) {
        let mut start = 0;
        for newline in memchr::memchr_iter(b'\n', lines) {
            self.process_raw_line(&lines[start..newline], now);
            start = newline + 1;
        }
        self.process_raw_line(&lines[start..], now);
    }

    fn process_raw_line(&mut self, raw: &[u8], now: SystemTime) {
        let text = String::from_utf8_lossy(raw);
        let line = text.trim();
        if !line.is_empty() {
            self.process_line(line, now);
        }
    }

    pub fn spawn(mut self, now: Now, cancel: CancellationToken) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let dir_present = self.vrchat_dir.is_dir();
                if dir_present {
                    self.poll_once(now());
                }
                let time = now();
                self.fire_due(time);
                let mut wait = if dir_present {
                    POLL_INTERVAL
                } else {
                    MISSING_DIR_INTERVAL
                };
                if let Some(deadline) = self.next_deadline() {
                    wait = wait.min(deadline.duration_since(time).unwrap_or_default());
                }
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                }
            }
        })
    }
}

fn read_from_into(path: &Path, offset: u64, bytes: &mut Vec<u8>) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return false;
    }
    file.read_to_end(bytes).is_ok()
}
