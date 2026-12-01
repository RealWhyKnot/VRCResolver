use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FILETIME};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessHandleCount, GetProcessTimes,
};

use super::{MemoryStatus, ProcessUsage};

fn ticks(filetime: &FILETIME) -> u64 {
    (u64::from(filetime.dwHighDateTime) << 32) | u64::from(filetime.dwLowDateTime)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn process_usage() -> Option<ProcessUsage> {
    // SAFETY: GetCurrentProcess takes no pointers and returns the current-process pseudo-handle.
    let process = unsafe { GetCurrentProcess() };
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: process is the current-process handle and each FILETIME output is a distinct writable value.
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    // SAFETY: PROCESS_MEMORY_COUNTERS_EX contains only integer fields, valid when zeroed.
    let mut memory_counters = unsafe { std::mem::zeroed::<PROCESS_MEMORY_COUNTERS_EX>() };
    let size = u32::try_from(std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>()).unwrap_or(0);
    memory_counters.cb = size;
    // SAFETY: mem is writable for size bytes, starts with the required prefix, and cb equals size.
    let memory_ok =
        unsafe { K32GetProcessMemoryInfo(process, (&raw mut memory_counters).cast(), size) } != 0;
    let mut handles = 0u32;
    // SAFETY: process is the current-process handle and handles is a live writable u32.
    let handles_ok = unsafe { GetProcessHandleCount(process, &mut handles) } != 0;
    let bytes = |number: usize| u64::try_from(number).unwrap_or(u64::MAX);
    Some(ProcessUsage {
        cpu_100ns: ticks(&kernel).saturating_add(ticks(&user)),
        working_set: if memory_ok {
            bytes(memory_counters.WorkingSetSize)
        } else {
            0
        },
        peak_working_set: if memory_ok {
            bytes(memory_counters.PeakWorkingSetSize)
        } else {
            0
        },
        private_bytes: if memory_ok {
            bytes(memory_counters.PrivateUsage)
        } else {
            0
        },
        handles: if handles_ok { handles } else { 0 },
    })
}

pub fn memory_status() -> Option<MemoryStatus> {
    // SAFETY: MEMORYSTATUSEX contains only integer fields, valid when zeroed.
    let mut status = unsafe { std::mem::zeroed::<MEMORYSTATUSEX>() };
    status.dwLength = u32::try_from(std::mem::size_of::<MEMORYSTATUSEX>()).unwrap_or(0);
    // SAFETY: status is writable with dwLength initialized to its actual size.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    Some(MemoryStatus {
        total: status.ullTotalPhys,
        available: status.ullAvailPhys,
    })
}

pub fn cpu_name() -> Option<String> {
    let key = wide(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0");
    let value = wide("ProcessorNameString");
    let mut buffer = [0u16; 256];
    let mut len = u32::try_from(std::mem::size_of_val(&buffer)).unwrap_or(0);
    // SAFETY: key and value are NUL-terminated and len is the byte capacity of the writable UTF-16 buffer.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let chars = (usize::try_from(len).expect("Windows pointer width holds the buffer length") / 2)
        .min(buffer.len());
    let name = String::from_utf16_lossy(&buffer[..chars]);
    let name = name
        .trim_end_matches('\0')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!name.is_empty()).then_some(name)
}
