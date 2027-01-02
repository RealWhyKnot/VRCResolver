use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use vrcr_shared::console::{Component, Console};
pub use vrcr_shared::hosts::{
    ADD_ARGUMENT, MARKER_IP, REMOVE_ARGUMENT, contains_bypass_entry, hosts_path,
    line_is_bypass_entry,
};

use crate::maintenance::SetupError;
use vrcr_shared::log::Log;
use vrcr_shared::trust_gateway::GATEWAY_HOST;
use vrcr_shared::windows::Elevated;

use crate::clock::Now;

pub const TICK_INTERVAL: Duration = Duration::from_secs(60);
pub const ELEVATION_TIMEOUT: Duration = Duration::from_secs(60);
const READ_ATTEMPTS: u32 = 3;
const READ_RETRY_DELAY: Duration = Duration::from_millis(200);
const DECLINED_REASON: &str = "UAC declined or write blocked";

pub const HOSTS_EOL: &str = if cfg!(target_os = "linux") {
    "\n"
} else {
    "\r\n"
};

fn error_text(error: &io::Error) -> String {
    format!("{:?}: {error}", error.kind())
}

pub fn read_bypass_state(path: &Path) -> Result<bool, String> {
    let mut last = String::from("<unknown>");
    for attempt in 1..=READ_ATTEMPTS {
        match fs::read(path) {
            Ok(bytes) => return Ok(contains_bypass_entry(&String::from_utf8_lossy(&bytes))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return Err(error_text(&error));
            }
            Err(error) => last = error_text(&error),
        }
        if attempt < READ_ATTEMPTS {
            thread::sleep(READ_RETRY_DELAY);
        }
    }
    Err(last)
}

pub fn run_add(path: &Path, console: &Console) -> i32 {
    if read_bypass_state(path) == Ok(true) {
        return 0;
    }
    let appended = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .and_then(|mut file| {
            write!(
                file,
                "{HOSTS_EOL}{MARKER_IP} {GATEWAY_HOST} # VRCResolver{HOSTS_EOL}"
            )
        });
    match appended {
        Ok(()) => 0,
        Err(error) => {
            console.event(vrcr_shared::console::Notice::HostsAddFailed);
            console.log_error(Component::Hosts, &format!("add failed: {error}"));
            1
        }
    }
}

fn split_raw_lines(bytes: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    for newline in memchr::memchr_iter(b'\n', bytes) {
        lines.push(&bytes[start..=newline]);
        start = newline + 1;
    }
    if start < bytes.len() {
        lines.push(&bytes[start..]);
    }
    lines
}

fn write_hosts_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or("hosts");
    let temporary = parent.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let permissions = fs::metadata(path)
        .ok()
        .map(|metadata| metadata.permissions());
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.flush()
        });
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Some(permissions) = permissions {
        let _ = fs::set_permissions(&temporary, permissions);
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

pub fn run_remove(path: &Path, console: &Console) -> i32 {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return 0,
        Err(error) => {
            console.event(vrcr_shared::console::Notice::HostsRemoveFailed);
            console.log_error(Component::Hosts, &format!("remove failed: {error}"));
            return 1;
        }
    };
    let mut output = Vec::with_capacity(bytes.len());
    let mut removed = false;
    for raw_line in split_raw_lines(&bytes) {
        let body = raw_line.strip_suffix(b"\n").unwrap_or(raw_line);
        let body = body.strip_suffix(b"\r").unwrap_or(body);
        if line_is_bypass_entry(&String::from_utf8_lossy(body)) {
            removed = true;
        } else {
            output.extend_from_slice(raw_line);
        }
    }
    if !removed {
        return 0;
    }
    match write_hosts_atomic(path, &output) {
        Ok(()) => 0,
        Err(error) => {
            console.event(vrcr_shared::console::Notice::HostsRemoveFailed);
            console.log_error(Component::Hosts, &format!("remove failed: {error}"));
            1
        }
    }
}

pub type ReadState = Box<dyn Fn() -> Result<bool, String> + Send + Sync>;
pub type Elevate = Box<dyn Fn(&str) -> Elevated + Send + Sync>;
type Approve = Box<dyn Fn() -> bool + Send + Sync>;

pub struct HostsManager {
    read: ReadState,
    elevate: Elevate,
    approve: Approve,
    console: Console,
    prompt: Mutex<()>,
    declined: AtomicBool,
}

impl HostsManager {
    pub fn new(read: ReadState, elevate: Elevate, console: Console) -> HostsManager {
        HostsManager {
            read,
            elevate,
            approve: Box::new(|| true),
            console,
            prompt: Mutex::new(()),
            declined: AtomicBool::new(false),
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn system(console: Console, approve: Approve) -> HostsManager {
        let path = hosts_path();
        let mut manager = HostsManager::new(
            Box::new(move || read_bypass_state(&path)),
            Box::new(|argument| match std::env::current_exe() {
                Ok(executable) => {
                    vrcr_shared::windows::run_elevated(&executable, argument, ELEVATION_TIMEOUT)
                }
                Err(error) => Elevated::Failed(format!("find watchdog executable: {error}")),
            }),
            console,
        );
        manager.approve = approve;
        manager
    }

    pub fn read_state(&self) -> Result<bool, String> {
        (self.read)()
    }

    pub fn is_active(&self) -> bool {
        self.read_state() == Ok(true)
    }

    pub fn prompt_in_flight(&self) -> bool {
        matches!(
            self.prompt.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    pub fn declined_this_session(&self) -> bool {
        self.declined.load(Ordering::Acquire)
    }

    fn report_elevation(&self, outcome: Elevated, repair: bool) -> Elevated {
        match &outcome {
            Elevated::Exited(_) => {}
            Elevated::TimedOut => {
                if !repair {
                    self.console
                        .event(vrcr_shared::console::Notice::HostsSetupSlow);
                }
                self.console.log_warn(
                    Component::Hosts,
                    "elevation child still running after 60s -- continuing without hosts entry.",
                );
            }
            Elevated::Declined => {
                if !repair {
                    self.console
                        .event(vrcr_shared::console::Notice::HostsPermissionDeclined);
                }
                self.console.log_write(
                    Component::Hosts,
                    "Permission declined. The hosts entry was left unchanged.",
                );
            }
            Elevated::Failed(text) => {
                if !repair {
                    self.console
                        .event(vrcr_shared::console::Notice::HostsSetupLaunchFailed);
                }
                self.console
                    .log_warn(Component::Hosts, &format!("elevation error: {text}"));
            }
        }
        outcome
    }

    pub fn ensure_entry(&self) {
        let _guard = match self.prompt.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        if !self.declined_this_session() {
            let _ = self.ensure_locked(false, self.approve.as_ref());
        }
    }

    #[cfg(any(test, windows, target_os = "linux"))]
    pub(crate) fn setup_pass<Before>(
        &self,
        repair: bool,
        before_hosts: impl FnOnce() -> Before,
        approve: &dyn Fn() -> bool,
    ) -> (Before, Result<bool, SetupError>) {
        let _guard = self
            .prompt
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if repair {
            self.declined.store(false, Ordering::Release);
        }
        (before_hosts(), self.ensure_locked(repair, approve))
    }

    fn ensure_locked(&self, repair: bool, approve: &dyn Fn() -> bool) -> Result<bool, SetupError> {
        match self.read_state() {
            Ok(true) => return Ok(false),
            Ok(false) => {}
            Err(text) => {
                if !repair {
                    self.console
                        .event(vrcr_shared::console::Notice::HostsSetupIncomplete);
                }
                self.console.log_warn(
                    Component::Hosts,
                    &format!("could not read hosts file: {text}"),
                );
                return Err(SetupError::Failed);
            }
        }
        let outcome = if approve() {
            (self.elevate)(ADD_ARGUMENT)
        } else {
            Elevated::Declined
        };
        let outcome = self.report_elevation(outcome, repair);
        let launched = matches!(outcome, Elevated::Exited(_) | Elevated::TimedOut);
        if self.is_active() {
            if launched {
                self.console.log_write(
                    Component::Hosts,
                    &format!("added {MARKER_IP} {GATEWAY_HOST}"),
                );
            }
            return Ok(launched);
        }
        self.declined.store(true, Ordering::Release);
        if launched {
            if !repair {
                self.console
                    .event(vrcr_shared::console::Notice::HostsSetupIncomplete);
            }
            self.console.log_warn(
                Component::Hosts,
                "entry not present after elevation -- public-instance support may not work.",
            );
        }
        match outcome {
            Elevated::Declined => Err(SetupError::Declined),
            _ => Err(SetupError::Failed),
        }
    }

    pub fn remove_entry_if_present(&self) {
        if self.is_active() {
            self.report_elevation((self.elevate)(REMOVE_ARGUMENT), false);
        }
    }
}

pub trait HostsControl: Send + Sync {
    fn read_state(&self) -> Result<bool, String>;
    fn ensure_entry(&self) -> Result<(), String>;
    fn is_active(&self) -> bool;
    fn prompt_in_flight(&self) -> bool;
    fn declined_this_session(&self) -> bool;
}

impl HostsControl for HostsManager {
    fn read_state(&self) -> Result<bool, String> {
        HostsManager::read_state(self)
    }

    fn ensure_entry(&self) -> Result<(), String> {
        HostsManager::ensure_entry(self);
        Ok(())
    }

    fn is_active(&self) -> bool {
        HostsManager::is_active(self)
    }

    fn prompt_in_flight(&self) -> bool {
        HostsManager::prompt_in_flight(self)
    }

    fn declined_this_session(&self) -> bool {
        HostsManager::declined_this_session(self)
    }
}

#[derive(Default)]
struct TickState {
    last_present: Option<bool>,
    gave_up: bool,
}

pub struct HostsTicker {
    hosts: Arc<dyn HostsControl>,
    now: Now,
    console: Console,
    log: Log,
    state: Mutex<TickState>,
}

impl HostsTicker {
    pub fn new(hosts: Arc<dyn HostsControl>, now: Now, console: Console, log: Log) -> HostsTicker {
        HostsTicker {
            hosts,
            now,
            console,
            log,
            state: Mutex::new(TickState::default()),
        }
    }

    pub fn tick(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let present = match self.hosts.read_state() {
            Ok(flag) => flag,
            Err(text) => {
                if state.last_present.is_some() {
                    self.console.log_warn(
                        Component::Hosts,
                        &format!("tick: hosts file unreadable ({text}) -- skipping check"),
                    );
                    state.last_present = None;
                }
                return;
            }
        };
        if present {
            state.gave_up = false;
            if state.last_present != Some(true) {
                self.console.log_write(
                    Component::Hosts,
                    &format!("tick: {GATEWAY_HOST} entry present"),
                );
                state.last_present = Some(true);
            }
            return;
        }
        if state.gave_up {
            state.last_present = Some(false);
            return;
        }
        if self.hosts.prompt_in_flight() {
            return;
        }
        if self.hosts.declined_this_session() {
            state.last_present = Some(false);
            self.give_up(&mut state, DECLINED_REASON);
            return;
        }
        if state.last_present != Some(false) {
            self.console.log_write(
                Component::Hosts,
                &format!("tick: {GATEWAY_HOST} missing -- re-adding"),
            );
            state.last_present = Some(false);
        }
        let started = (self.now)();
        if let Err(text) = self.hosts.ensure_entry() {
            self.log.line(&format!("[hosts] re-add threw: {text}"));
            self.give_up(&mut state, &text);
            return;
        }
        if self.hosts.is_active() {
            let ms = (self.now)()
                .duration_since(started)
                .unwrap_or_default()
                .as_millis();
            self.console.log_write(
                Component::Hosts,
                &format!("tick: re-add succeeded in {ms} ms"),
            );
            state.last_present = Some(true);
            return;
        }
        if self.hosts.prompt_in_flight() {
            return;
        }
        self.give_up(&mut state, DECLINED_REASON);
        drop(state);
    }

    fn give_up(&self, state: &mut TickState, reason: &str) {
        state.gave_up = true;
        self.console.log_warn(
            Component::Hosts,
            &format!("tick: re-add failed ({reason}). Run repair to try again."),
        );
    }

    pub fn start(self: Arc<Self>, interval: Duration) -> TickerHandle {
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("hosts-ticker".to_owned())
            .spawn(move || {
                loop {
                    self.tick();
                    match stopped.recv_timeout(interval) {
                        Err(RecvTimeoutError::Timeout) => {}
                        Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            })
            .ok();
        TickerHandle {
            stop: Some(stop),
            thread,
        }
    }
}

pub struct TickerHandle {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl TickerHandle {
    pub fn is_running(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        drop(self.stop.take());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TickerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}
