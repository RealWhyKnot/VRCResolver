use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crate::windows::{self, ProcessInformation};

pub const CTRL_C_ARGUMENT: &str = "--send-ctrl-c";
pub const GRACE: Duration = Duration::from_secs(5);
pub const KILL_WAIT: Duration = Duration::from_secs(2);
pub const HELPER_WAIT: Duration = Duration::from_secs(5);
const DETACHED_PROCESS: u32 = 0x0000_0008;
const POLL: Duration = Duration::from_millis(50);

pub trait ProcessOperations {
    fn ctrl_c(&self, pid: u32) -> bool;
    fn wait_exit(&self, pid: u32, timeout: Duration) -> bool;
    fn terminate(&self, pid: u32) -> bool;
}

pub fn stop(operations: &dyn ProcessOperations, pid: u32) -> bool {
    if operations.ctrl_c(pid) && operations.wait_exit(pid, GRACE) {
        return true;
    }
    operations.terminate(pid);
    operations.wait_exit(pid, KILL_WAIT)
}

pub fn pids_named(processes: &[ProcessInformation], stems: &[&str], own_pid: u32) -> Vec<u32> {
    processes
        .iter()
        .filter(|process_information| process_information.pid != own_pid)
        .filter(|process_information| {
            let stem = windows::process_stem(&process_information.executable);
            stems.iter().any(|text| stem.eq_ignore_ascii_case(text))
        })
        .map(|process_information| process_information.pid)
        .collect()
}

pub fn helper_main(arguments: &[String]) -> Option<i32> {
    if arguments.first().map(String::as_str) != Some(CTRL_C_ARGUMENT) {
        return None;
    }
    let sent = arguments
        .get(1)
        .and_then(|part| part.parse::<u32>().ok())
        .is_some_and(windows::send_console_ctrl_c);
    Some(if sent { 0 } else { 1 })
}

pub struct SystemOperations {
    helper: PathBuf,
}

impl SystemOperations {
    pub fn new(helper: PathBuf) -> SystemOperations {
        SystemOperations { helper }
    }
}

impl ProcessOperations for SystemOperations {
    fn ctrl_c(&self, pid: u32) -> bool {
        let mut command = Command::new(&self.helper);
        command.arg(CTRL_C_ARGUMENT).arg(pid.to_string());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(DETACHED_PROCESS);
        }
        #[cfg(not(windows))]
        let _ = DETACHED_PROCESS;
        let Ok(mut child) = command.spawn() else {
            return false;
        };
        let deadline = Instant::now() + HELPER_WAIT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }

    fn wait_exit(&self, pid: u32, timeout: Duration) -> bool {
        windows::wait_for_exit(pid, timeout)
    }

    fn terminate(&self, pid: u32) -> bool {
        windows::terminate_process(pid)
    }
}
