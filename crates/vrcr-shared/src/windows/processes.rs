use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::ProcessInformation;

const FILETIME_TO_UNIX_SECS: u64 = 11_644_473_600;

pub fn list_processes() -> Vec<ProcessInformation> {
    snapshot_processes().unwrap_or_default()
}

fn utf16_stem_eq_ascii_ignore_case(raw: &[u16], expected: &str) -> bool {
    let trimmed = if raw.len() > 4
        && raw[raw.len() - 4].eq(&u16::from(b'.'))
        && raw[raw.len() - 3].to_le_bytes()[1] == 0
        && raw[raw.len() - 2].to_le_bytes()[1] == 0
        && raw[raw.len() - 1].to_le_bytes()[1] == 0
        && [
            raw[raw.len() - 3].to_le_bytes()[0],
            raw[raw.len() - 2].to_le_bytes()[0],
            raw[raw.len() - 1].to_le_bytes()[0],
        ]
        .eq_ignore_ascii_case(b"exe")
    {
        &raw[..raw.len() - 4]
    } else {
        raw
    };
    let expected = expected.as_bytes();
    if trimmed.len() != expected.len() {
        return false;
    }
    trimmed.iter().zip(expected.iter()).all(|(&unit, &byte)| {
        u8::try_from(unit).is_ok_and(|ascii| ascii.eq_ignore_ascii_case(&byte))
    })
}

pub fn process_pids_by_stem(stem: &str) -> Option<Vec<u32>> {
    if !stem.is_ascii() {
        return Some(
            snapshot_processes()?
                .into_iter()
                .filter(|process| {
                    super::process_stem(&process.executable).eq_ignore_ascii_case(stem)
                })
                .map(|process| process.pid)
                .collect(),
        );
    }
    // SAFETY: The snapshot API takes only scalar arguments and returns an owned handle or failure.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
        return None;
    }
    let mut output = Vec::new();
    // SAFETY: PROCESSENTRY32W contains only integers and fixed-size arrays, valid when zeroed.
    let mut entry = unsafe { std::mem::zeroed::<PROCESSENTRY32W>() };
    entry.dwSize = u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0);
    // SAFETY: snapshot is a valid snapshot and entry is writable with dwSize initialized.
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        let len = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        if utf16_stem_eq_ascii_ignore_case(&entry.szExeFile[..len], stem) {
            output.push(entry.th32ProcessID);
        }
        // SAFETY: snapshot remains open and entry is the same initialized writable PROCESSENTRY32W.
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    // SAFETY: snapshot is the successfully opened snapshot handle and is closed exactly once.
    unsafe { CloseHandle(snapshot) };
    Some(output)
}

pub fn snapshot_processes() -> Option<Vec<ProcessInformation>> {
    // SAFETY: The snapshot API takes only scalar arguments and returns an owned handle or failure.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
        return None;
    }
    let mut output = Vec::new();
    // SAFETY: PROCESSENTRY32W contains only integers and fixed-size arrays, valid when zeroed.
    let mut entry = unsafe { std::mem::zeroed::<PROCESSENTRY32W>() };
    entry.dwSize = u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0);
    // SAFETY: snap is a valid snapshot and entry is writable with dwSize initialized.
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        let raw = entry.szExeFile;
        let len = raw
            .iter()
            .position(|&count| count == 0)
            .unwrap_or(raw.len());
        output.push(ProcessInformation {
            pid: entry.th32ProcessID,
            parent_pid: entry.th32ParentProcessID,
            executable: String::from_utf16_lossy(&raw[..len]),
        });
        // SAFETY: snap remains open and entry is the same initialized writable PROCESSENTRY32W.
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    // SAFETY: snap is the successfully opened snapshot handle and is closed exactly once.
    unsafe { CloseHandle(snapshot) };
    Some(output)
}

pub fn process_start_time(pid: u32) -> Option<SystemTime> {
    // SAFETY: OpenProcess takes scalar arguments and returns an owned handle or null.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: handle is open and each FILETIME output points to a distinct live writable value.
    let ok = unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
    // SAFETY: handle is the successfully opened process handle and is closed exactly once.
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return None;
    }
    let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let since_1601 = Duration::from_nanos(ticks.saturating_mul(100));
    since_1601
        .checked_sub(Duration::from_secs(FILETIME_TO_UNIX_SECS))
        .map(|duration| UNIX_EPOCH + duration)
}
