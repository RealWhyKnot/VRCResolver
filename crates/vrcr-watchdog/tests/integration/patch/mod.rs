#[cfg(windows)]
use std::fs::File;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::common::mesh::Capture;
use tempfile::TempDir;
use vrcr_shared::console::Console;
use vrcr_shared::log::Log;
use vrcr_shared::wrapper_identity;
use vrcr_watchdog::maintenance::patch::{
    PatchConfig, PatchManager, atomic_copy, is_target_in_use, restore_ytdlp_in_tools,
    vrc_process_state_line,
};

const PE_OFFSET: usize = 0x80;
const DIRECTORIES: usize = PE_OFFSET + 24 + 112;
const COOKIE_TRAILER: usize = 80;

fn bundled_len() -> usize {
    usize::try_from(wrapper_identity::OURS_SIZE_CEILING).unwrap_or(0) + 4096
}

fn non_pe(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| {
            u8::try_from((index * 7 + 1) & 0xFF).expect("masked fixture value fits one byte")
        })
        .collect()
}

fn skeleton(len: usize) -> Vec<u8> {
    let mut bytes = non_pe(len);
    bytes[PE_OFFSET..DIRECTORIES + 16 * 8].fill(0);
    bytes[0] = b'M';
    bytes[1] = b'Z';
    bytes[0x3C..0x40].copy_from_slice(&u32::try_from(PE_OFFSET).unwrap_or(0).to_le_bytes());
    bytes[PE_OFFSET..PE_OFFSET + 4].copy_from_slice(b"PE\0\0");
    bytes[PE_OFFSET + 24..PE_OFFSET + 26].copy_from_slice(&0x20Bu16.to_le_bytes());
    bytes
}

fn signed(len: usize, cert: usize) -> Vec<u8> {
    let mut bytes = skeleton(len);
    let start = u32::try_from(len - cert).unwrap_or(0);
    bytes[DIRECTORIES + 32..DIRECTORIES + 36].copy_from_slice(&start.to_le_bytes());
    bytes[DIRECTORIES + 36..DIRECTORIES + 40]
        .copy_from_slice(&u32::try_from(cert).unwrap_or(0).to_le_bytes());
    bytes
}

fn unsigned_with_cookie(len: usize) -> Vec<u8> {
    let mut bytes = skeleton(len);
    let cookie = wrapper_identity::PYINSTALLER_COOKIE;
    let at = len - cookie.len() - COOKIE_TRAILER;
    bytes[at..at + cookie.len()].copy_from_slice(cookie);
    bytes[at + cookie.len()..].fill(0);
    bytes
}

fn cut(mut bytes: Vec<u8>, count: usize) -> Vec<u8> {
    bytes.truncate(bytes.len() - count);
    bytes
}

fn vrc_bundled() -> Vec<u8> {
    unsigned_with_cookie(bundled_len())
}

fn wrapper_bytes() -> Vec<u8> {
    let mut bytes: Vec<u8> = (0..8192)
        .map(|index| u8::try_from((index * 31) & 0xFF).expect("masked fixture value fits one byte"))
        .collect();
    let marker = wrapper_identity::marker();
    bytes[256..256 + marker.len()].copy_from_slice(&marker);
    bytes
}

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
}

struct Rig {
    dir: TempDir,
    install: PathBuf,
    tools: PathBuf,
    state: PathBuf,
    wrapper: PathBuf,
    target: PathBuf,
    backup: PathBuf,
    output: Capture,
}

impl Rig {
    fn new() -> Rig {
        let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
        let install = dir.path().join("install");
        let tools = dir.path().join("vrc-tools");
        let state = dir.path().join("state");
        fs::create_dir_all(install.join("tools")).unwrap_or_else(|error| panic!("{error}"));
        fs::create_dir_all(&tools).unwrap_or_else(|error| panic!("{error}"));
        Rig {
            wrapper: install.join("tools").join("yt-dlp.exe"),
            target: tools.join("yt-dlp.exe"),
            backup: tools.join("yt-dlp-og.exe"),
            install,
            tools,
            state,
            dir,
            output: Capture::default(),
        }
    }

    fn console(&self) -> Console {
        self.output.console()
    }

    fn log_path(&self) -> PathBuf {
        self.dir.path().join("watchdog.log")
    }

    fn manager_with(&self, tools: Option<PathBuf>, tick: Duration) -> Arc<PatchManager> {
        Arc::new(PatchManager::new(
            PatchConfig {
                install_dir: self.install.clone(),
                vrc_tools_dir: tools,
                state_dir: self.state.clone(),
                tick_delay: tick,
            },
            self.console(),
            Log::to_file(&self.log_path()),
        ))
    }

    fn manager(&self) -> Arc<PatchManager> {
        self.manager_with(Some(self.tools.clone()), Duration::from_secs(3))
    }

    fn write_wrapper(&self) {
        write(&self.wrapper, &wrapper_bytes());
    }

    fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.tools)
            .unwrap_or_else(|error| panic!("{error}"))
            .flatten()
            .filter(|entry| entry.path().is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn flag(&self) -> PathBuf {
        self.state.join("clean_exit.flag")
    }

    fn log_text(&self) -> String {
        fs::read_to_string(self.log_path()).unwrap_or_default()
    }

    fn snapshot(&self) -> Vec<(String, u64, SystemTime)> {
        let mut items: Vec<(String, u64, SystemTime)> = fs::read_dir(&self.tools)
            .unwrap_or_else(|error| panic!("{error}"))
            .flatten()
            .map(|entry| {
                let metadata = entry.metadata().unwrap_or_else(|error| panic!("{error}"));
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    metadata.len(),
                    metadata.modified().unwrap_or(UNIX_EPOCH),
                )
            })
            .collect();
        items.sort();
        items
    }
}

#[cfg(windows)]
fn ping_padded_past_the_ceiling() -> Vec<u8> {
    let root =
        std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let ping = read(&root.join("System32").join("PING.EXE"));
    let mut content = vec![0u8; bundled_len()];
    content[..ping.len()].copy_from_slice(&ping);
    let cookie = wrapper_identity::PYINSTALLER_COOKIE;
    let at = content.len() - cookie.len() - COOKIE_TRAILER;
    content[at..at + cookie.len()].copy_from_slice(cookie);
    content
}

mod capture_cases;

mod contracts_cases;

mod guards_cases;

mod recovery_cases;

mod restore_cases;

mod vrchat_exit_cases;
