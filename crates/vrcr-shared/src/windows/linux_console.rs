use std::collections::VecDeque;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use super::{CTRL_HANDLER, CtrlEvent, CtrlHandler, KeyEvent};

#[derive(Debug)]
pub enum MutexError {
    AccessDenied,
    Other(io::Error),
}

pub struct NamedMutex {
    file: File,
    owned: bool,
}

impl NamedMutex {
    pub fn create(name: &str) -> Result<NamedMutex, MutexError> {
        let dir = lock_dir();
        ensure_private_lock_dir(&dir)?;
        let sanitized: String = name
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        let path = dir.join(format!("{sanitized}.lock"));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::PermissionDenied {
                    MutexError::AccessDenied
                } else {
                    MutexError::Other(error)
                }
            })?;
        Ok(NamedMutex { file, owned: false })
    }

    pub fn try_acquire(&mut self) -> bool {
        if self.owned {
            return true;
        }
        let fd = self.file.as_raw_fd();
        // SAFETY: fd is owned by self.file and flock operates purely on an open file descriptor.
        let locked = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) == 0 };
        if locked {
            self.owned = true;
        }
        locked
    }
}

impl Drop for NamedMutex {
    fn drop(&mut self) {
        if self.owned {
            let fd = self.file.as_raw_fd();
            // SAFETY: fd is still open in self.file and this instance holds the flock.
            unsafe {
                let _ = libc::flock(fd, libc::LOCK_UN);
            }
        }
    }
}

fn ensure_private_lock_dir(dir: &Path) -> Result<(), MutexError> {
    if let Err(error) = DirBuilder::new().recursive(true).mode(0o700).create(dir)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(if error.kind() == io::ErrorKind::PermissionDenied {
            MutexError::AccessDenied
        } else {
            MutexError::Other(error)
        });
    }
    let metadata = fs::symlink_metadata(dir).map_err(|error| {
        if error.kind() == io::ErrorKind::PermissionDenied {
            MutexError::AccessDenied
        } else {
            MutexError::Other(error)
        }
    })?;
    if !metadata.file_type().is_dir() {
        return Err(MutexError::AccessDenied);
    }
    // SAFETY: geteuid is a thread-safe POSIX call with no pointers or invariants.
    let uid = unsafe { libc::geteuid() };
    if metadata.uid() != uid {
        return Err(MutexError::AccessDenied);
    }
    if metadata.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                MutexError::AccessDenied
            } else {
                MutexError::Other(error)
            }
        })?;
    }
    Ok(())
}

fn lock_dir() -> PathBuf {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty())
    {
        return PathBuf::from(runtime_dir).join("vrcresolver");
    }
    // SAFETY: geteuid is a thread-safe POSIX call with no pointers or invariants.
    let uid = unsafe { libc::geteuid() };
    std::env::temp_dir().join(format!("vrcresolver-{uid}"))
}

pub fn enable_vt_output() -> bool {
    true
}

pub fn disable_quick_edit() -> &'static str {
    "unavailable"
}

pub fn console_width() -> Option<usize> {
    // SAFETY: libc::winsize is plain old data and initialized by ioctl before reading ws_col.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: STDOUT_FILENO is a standard descriptor and TIOCGWINSZ writes into a winsize buffer.
    if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &raw mut size) } != 0 {
        return None;
    }
    let columns = usize::from(size.ws_col);
    (columns > 0).then_some(columns)
}

fn signal_mask() -> libc::sigset_t {
    // SAFETY: sigset_t is plain old data initialized by sigemptyset before use.
    let mut mask: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: mask is a live writable sigset_t and all signal constants are valid POSIX signals.
    unsafe {
        libc::sigemptyset(&raw mut mask);
        libc::sigaddset(&raw mut mask, libc::SIGINT);
        libc::sigaddset(&raw mut mask, libc::SIGTERM);
        libc::sigaddset(&raw mut mask, libc::SIGHUP);
    }
    mask
}

pub fn prepare_signals() {
    let mask = signal_mask();
    // SAFETY: mask is a valid initialized sigset_t; blocking signals before spawning threads ensures all threads inherit the mask.
    unsafe {
        let _ = libc::pthread_sigmask(libc::SIG_BLOCK, &raw const mask, std::ptr::null_mut());
    }
}

pub fn install_ctrl_handler(handler: CtrlHandler) -> bool {
    if CTRL_HANDLER.set(handler).is_err() {
        return false;
    }
    let mask = signal_mask();
    // SAFETY: mask is a valid initialized sigset_t.
    unsafe {
        let _ = libc::pthread_sigmask(libc::SIG_BLOCK, &raw const mask, std::ptr::null_mut());
    }
    // SAFETY: mask is a valid initialized sigset_t; signalfd creates a new file descriptor with SFD_CLOEXEC.
    let signal_fd = unsafe { libc::signalfd(-1, &raw const mask, libc::SFD_CLOEXEC) };
    if signal_fd < 0 {
        return false;
    }

    std::thread::Builder::new()
        .name("linux-signals".to_owned())
        .spawn(move || dispatch_signals(signal_fd))
        .is_ok()
}

fn dispatch_signals(signal_fd: i32) {
    let record_size = std::mem::size_of::<libc::signalfd_siginfo>();
    loop {
        // SAFETY: signalfd_siginfo is plain old data and filled completely by read before inspecting fields.
        let mut signal_record: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
        // SAFETY: signal_fd is owned by this thread and signal_record is writable for record_size bytes.
        let count = unsafe { libc::read(signal_fd, (&raw mut signal_record).cast(), record_size) };
        if count <= 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        let Ok(received) = libc::c_int::try_from(signal_record.ssi_signo) else {
            continue;
        };
        let event = match received {
            libc::SIGINT => CtrlEvent::CtrlC,
            libc::SIGHUP => CtrlEvent::Close,
            _ => CtrlEvent::Shutdown,
        };
        if let Some(handler) = CTRL_HANDLER.get() {
            handler(event);
        }
    }
    // SAFETY: signal_fd is owned by this thread and closed once when the loop exits.
    unsafe {
        let _ = libc::close(signal_fd);
    }
}

pub struct KeyReader {
    fd: i32,
    original: libc::termios,
    pending: Mutex<VecDeque<KeyEvent>>,
}

impl KeyReader {
    pub fn open() -> Option<KeyReader> {
        let fd = libc::STDIN_FILENO;
        // SAFETY: isatty is safe on any integer descriptor.
        if unsafe { libc::isatty(fd) } == 0 {
            return None;
        }
        // SAFETY: termios is plain old data and filled by tcgetattr.
        let mut original: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: fd is a checked TTY and original is a live writable termios buffer.
        if unsafe { libc::tcgetattr(fd, &raw mut original) } != 0 {
            return None;
        }
        let mut raw = original;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO);
        raw.c_iflag &= !(libc::IXON | libc::ICRNL);
        raw.c_cc[libc::VMIN] = 0;
        raw.c_cc[libc::VTIME] = 0;
        // SAFETY: fd is a checked TTY and raw is a valid modified copy of original termios.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw const raw) } != 0 {
            return None;
        }
        Some(KeyReader {
            fd,
            original,
            pending: Mutex::new(VecDeque::new()),
        })
    }

    pub fn read(&self, timeout: Duration) -> io::Result<Option<KeyEvent>> {
        if let Some(next) = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
        {
            return Ok(Some(next));
        }
        if !poll_readable(self.fd, timeout)? {
            return Ok(None);
        }
        let mut buffer = [0u8; 32];
        // SAFETY: self.fd is stdin TTY and buffer is a live writable byte array.
        let count = unsafe { libc::read(self.fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if count <= 0 {
            return Ok(None);
        }
        let len = usize::try_from(count).unwrap_or(0);
        let events = decode_ansi_bytes(&buffer[..len]);
        let mut queue = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for event in events {
            queue.push_back(event);
        }
        Ok(queue.pop_front())
    }
}

impl Drop for KeyReader {
    fn drop(&mut self) {
        // SAFETY: self.fd is the stdin TTY whose original termios was saved in KeyReader::open.
        unsafe {
            let _ = libc::tcsetattr(self.fd, libc::TCSANOW, &raw const self.original);
        }
    }
}

fn poll_readable(fd: i32, timeout: Duration) -> io::Result<bool> {
    let millis = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    let mut poll_fd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll_fd is a valid 1-element pollfd structure.
    let ready = unsafe { libc::poll(&raw mut poll_fd, 1, millis) };
    if ready < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(error);
    }
    Ok(ready > 0 && (poll_fd.revents & libc::POLLIN) != 0)
}

fn decode_ansi_bytes(bytes: &[u8]) -> Vec<KeyEvent> {
    let mut events = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == 0x1B {
            if let Some((event, consumed)) = decode_escape(&bytes[index..]) {
                events.push(event);
                index += consumed;
                continue;
            }
            events.push(KeyEvent {
                vk: 0x1B,
                character: 0,
                ctrl: false,
            });
            index += 1;
            continue;
        }
        if let Some(special) = decode_control(byte) {
            events.push(special);
            index += 1;
            continue;
        }
        let rest = &bytes[index..];
        let text = std::str::from_utf8(rest);
        match text {
            Ok(valid) => {
                if let Some(character) = valid.chars().next() {
                    push_utf16_events(character, &mut events);
                    index += character.len_utf8();
                } else {
                    index += 1;
                }
            }
            Err(error) => {
                let valid_len = error.valid_up_to();
                if valid_len > 0 {
                    if let Ok(prefix) = std::str::from_utf8(&rest[..valid_len]) {
                        for character in prefix.chars() {
                            push_utf16_events(character, &mut events);
                        }
                    }
                    index += valid_len;
                } else {
                    index += 1;
                }
            }
        }
    }
    events
}

fn push_utf16_events(character: char, events: &mut Vec<KeyEvent>) {
    let mut units = [0u16; 2];
    for unit in character.encode_utf16(&mut units) {
        events.push(KeyEvent {
            vk: 0,
            character: *unit,
            ctrl: false,
        });
    }
}

fn decode_control(byte: u8) -> Option<KeyEvent> {
    let (vk, ctrl) = match byte {
        0x03 => (0x43, true),
        0x08 | 0x7F => (0x08, false),
        0x09 => (0x09, false),
        0x0A | 0x0D => (0x0D, false),
        0x0C => (0x4C, true),
        0x15 => (0x55, true),
        _ => return None,
    };
    Some(KeyEvent {
        vk,
        character: 0,
        ctrl,
    })
}

fn decode_escape(slice: &[u8]) -> Option<(KeyEvent, usize)> {
    if slice.len() >= 3 && slice[1] == b'[' {
        let vk = match slice[2] {
            b'A' => Some(0x26),
            b'B' => Some(0x28),
            b'C' => Some(0x27),
            b'D' => Some(0x25),
            b'H' => Some(0x24),
            b'F' => Some(0x23),
            _ => None,
        };
        if let Some(code) = vk {
            return Some((
                KeyEvent {
                    vk: code,
                    character: 0,
                    ctrl: false,
                },
                3,
            ));
        }
        if slice.len() >= 4 && slice[3] == b'~' {
            let tilde_vk = match slice[2] {
                b'1' | b'7' => Some(0x24),
                b'3' => Some(0x2E),
                b'4' | b'8' => Some(0x23),
                _ => None,
            };
            if let Some(code) = tilde_vk {
                return Some((
                    KeyEvent {
                        vk: code,
                        character: 0,
                        ctrl: false,
                    },
                    4,
                ));
            }
        }
    }
    if slice.len() >= 3 && slice[1] == b'O' {
        let vk = match slice[2] {
            b'H' => Some(0x24),
            b'F' => Some(0x23),
            _ => None,
        };
        if let Some(code) = vk {
            return Some((
                KeyEvent {
                    vk: code,
                    character: 0,
                    ctrl: false,
                },
                3,
            ));
        }
    }
    None
}
