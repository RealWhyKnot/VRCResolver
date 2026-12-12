use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{MemoryStatus, ProcessInformation, ProcessUsage};

pub fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: kill with signal 0 only checks process existence and permissions without delivering a signal.
    let result = unsafe { libc::kill(raw_pid, 0) };
    if result != 0 {
        let code = std::io::Error::last_os_error().raw_os_error();
        if code != Some(libc::EPERM) {
            return false;
        }
    }
    !is_zombie(pid)
}

fn is_zombie(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some((_, after_comm)) = stat.rsplit_once(") ") else {
        return false;
    };
    after_comm.starts_with('Z')
}

pub fn list_processes() -> Vec<ProcessInformation> {
    snapshot_processes().unwrap_or_default()
}

pub fn process_pids_by_stem(stem: &str) -> Option<Vec<u32>> {
    let entries = fs::read_dir("/proc").ok()?;
    let mut pids = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_text) = name.to_str() else {
            continue;
        };
        let Ok(pid) = pid_text.parse::<u32>() else {
            continue;
        };
        if let Some(process_information) = read_process_information(pid)
            && super::process_stem(&process_information.executable).eq_ignore_ascii_case(stem)
        {
            pids.push(process_information.pid);
        }
    }
    Some(pids)
}

pub fn snapshot_processes() -> Option<Vec<ProcessInformation>> {
    let entries = fs::read_dir("/proc").ok()?;
    let mut processes = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_text) = name.to_str() else {
            continue;
        };
        let Ok(pid) = pid_text.parse::<u32>() else {
            continue;
        };
        if let Some(process_information) = read_process_information(pid) {
            processes.push(process_information);
        }
    }
    Some(processes)
}

fn read_process_information(pid: u32) -> Option<ProcessInformation> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = stat[open + 1..close].trim().to_owned();
    let rest = stat.get(close + 2..)?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?;
    if state == "Z" {
        return None;
    }
    let parent_pid = fields.next()?.parse::<u32>().unwrap_or(0);
    let executable = proton_or_comm_executable(pid, &comm);
    Some(ProcessInformation {
        pid,
        parent_pid,
        executable,
    })
}

fn proton_or_comm_executable(pid: u32, comm: &str) -> String {
    if let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline"))
        && let Some(executable_name) = extract_windows_executable_name(&cmdline)
    {
        return executable_name;
    }
    comm.to_owned()
}

fn extract_windows_executable_name(cmdline: &[u8]) -> Option<String> {
    for part in cmdline.split(|byte| *byte == 0) {
        if part.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(part);
        let base = text.rsplit(['\\', '/']).next().unwrap_or_default();
        if base.len() > 4
            && base.is_char_boundary(base.len() - 4)
            && base[base.len() - 4..].eq_ignore_ascii_case(".exe")
        {
            return Some(base.to_owned());
        }
    }
    None
}

pub fn process_start_time(pid: u32) -> Option<SystemTime> {
    let metadata = fs::metadata(format!("/proc/{pid}")).ok()?;
    metadata.modified().ok()
}

pub fn send_console_ctrl_c(pid: u32) -> bool {
    send_signal(pid, libc::SIGTERM)
}

pub fn terminate_process(pid: u32) -> bool {
    send_signal(pid, libc::SIGKILL)
}

fn send_signal(pid: u32, signal: libc::c_int) -> bool {
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if raw_pid <= 0 {
        return false;
    }
    // SAFETY: raw_pid is positive and signal is a valid POSIX signal constant.
    unsafe { libc::kill(raw_pid, signal) == 0 }
}

pub fn free_disk_bytes(path: &Path) -> Option<u64> {
    let target = if path.exists() {
        path
    } else {
        path.parent().unwrap_or_else(|| Path::new("/"))
    };
    let native_path = CString::new(target.as_os_str().as_bytes()).ok()?;
    // SAFETY: libc::statvfs is plain old data and valid when zeroed before passing to statvfs.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: native_path is a valid NUL-terminated string and stats is a live writable statvfs buffer.
    if unsafe { libc::statvfs(native_path.as_ptr(), &raw mut stats) } != 0 {
        return None;
    }
    stats.f_bavail.checked_mul(stats.f_frsize)
}

pub fn local_hour_minute_second() -> (u16, u16, u16) {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let Ok(raw_time) = libc::time_t::try_from(seconds) else {
        return fallback_utc_clock();
    };
    // SAFETY: libc::tm is plain old data and initialized by localtime_r before reading fields.
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: raw_time and local are valid pointers for localtime_r.
    let local_pointer = unsafe { libc::localtime_r(&raw const raw_time, &raw mut local) };
    if local_pointer.is_null() {
        return fallback_utc_clock();
    }
    let hour = u16::try_from(local.tm_hour).unwrap_or(0);
    let minute = u16::try_from(local.tm_min).unwrap_or(0);
    let second = u16::try_from(local.tm_sec).unwrap_or(0);
    (hour, minute, second)
}

fn fallback_utc_clock() -> (u16, u16, u16) {
    let stamp = crate::logutil::UtcStamp::at(SystemTime::now());
    let part = |value: u64| u16::try_from(value).unwrap_or(0);
    (part(stamp.hour), part(stamp.minute), part(stamp.second))
}

pub fn os_description() -> String {
    if let Ok(text) = fs::read_to_string("/etc/os-release") {
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("PRETTY_NAME=") {
                let cleaned = value.trim().trim_matches('"');
                if !cleaned.is_empty() {
                    return cleaned.to_owned();
                }
            }
        }
    }
    "Linux".to_owned()
}

pub fn process_usage() -> Option<ProcessUsage> {
    let statm = fs::read_to_string("/proc/self/statm").ok()?;
    let mut parts = statm.split_whitespace();
    let _total_pages = parts.next()?.parse::<u64>().ok()?;
    let resident_pages = parts.next()?.parse::<u64>().ok()?;
    // SAFETY: sysconf(_SC_PAGESIZE) is a thread-safe POSIX query returning the system page size.
    let raw_page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page_size = u64::try_from(raw_page).ok().unwrap_or(4096);
    let working_set = resident_pages.saturating_mul(page_size);
    let handles = fs::read_dir("/proc/self/fd").ok().map_or(0, |entries| {
        u32::try_from(entries.count()).unwrap_or(u32::MAX)
    });
    Some(ProcessUsage {
        cpu_100ns: process_cpu_100ns().unwrap_or(0),
        working_set,
        peak_working_set: working_set,
        private_bytes: working_set,
        handles,
    })
}

fn process_cpu_100ns() -> Option<u64> {
    let stat = fs::read_to_string("/proc/self/stat").ok()?;
    let (_, after_comm) = stat.rsplit_once(") ")?;
    let mut fields = after_comm.split_whitespace();
    let user_ticks = fields.nth(11)?.parse::<u64>().ok()?;
    let system_ticks = fields.next()?.parse::<u64>().ok()?;
    // SAFETY: sysconf(_SC_CLK_TCK) is a thread-safe POSIX query returning clock ticks per second.
    let raw_hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let ticks_per_second = u64::try_from(raw_hz)
        .ok()
        .filter(|hz| *hz > 0)
        .unwrap_or(100);
    let total_ticks = user_ticks.saturating_add(system_ticks);
    let duration = Duration::from_nanos(
        total_ticks
            .saturating_mul(1_000_000_000)
            .checked_div(ticks_per_second)
            .unwrap_or(0),
    );
    u64::try_from(duration.as_nanos() / 100).ok()
}

pub fn memory_status() -> Option<MemoryStatus> {
    let meminfo = fs::read_to_string("/proc/meminfo").ok()?;
    let mut total_kib = None;
    let mut available_kib = None;
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kib = rest
                .split_whitespace()
                .next()
                .and_then(|number| number.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            available_kib = rest
                .split_whitespace()
                .next()
                .and_then(|number| number.parse::<u64>().ok());
        }
    }
    Some(MemoryStatus {
        total: total_kib?.saturating_mul(1024),
        available: available_kib?.saturating_mul(1024),
    })
}

pub fn cpu_name() -> Option<String> {
    let cpuinfo = fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in cpuinfo.lines() {
        if let Some((_, value)) = line.split_once(':')
            && line.trim_start().starts_with("model name")
        {
            let cleaned = value.trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}
