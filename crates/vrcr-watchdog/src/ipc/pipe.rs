use std::ffi::c_void;
use std::io;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub fn pipe_sddl(owner_sid: &str) -> String {
    format!(
        "O:{owner_sid}G:{owner_sid}D:(A;;0x1f019f;;;{owner_sid})(A;;0x1f019f;;;SY)S:(ML;;NW;;;LW)"
    )
}

struct Token(HANDLE);

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: Token owns the non-null handle returned by OpenProcessToken and closes it once.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Local owns memory allocated by the security APIs with LocalAlloc and frees it once.
            unsafe {
                LocalFree(self.0);
            }
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn from_wide(part: *const u16) -> String {
    let mut len = 0usize;
    // SAFETY: The caller supplies a live NUL-terminated UTF-16 allocation for the entire scan and copy.
    unsafe {
        while *part.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(part, len))
    }
}

pub fn current_user_sid() -> io::Result<String> {
    // SAFETY: Owned handles and aligned buffers stay live; successful SID conversion returns NUL-terminated text.
    unsafe {
        let mut raw: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = Token(raw);
        let mut needed = 0u32;
        GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let size = usize::try_from(needed).map_err(io::Error::other)?;
        let mut buffer = vec![0u64; size.div_ceil(8)];
        if GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let user = &*(buffer.as_ptr().cast::<TOKEN_USER>());
        let mut text: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let text = Local(text.cast());
        Ok(from_wide(text.0.cast()))
    }
}

pub fn create(path: &str, sddl: &str) -> io::Result<NamedPipeServer> {
    let wide_sddl = wide(sddl);
    // SAFETY: SDDL is NUL-terminated and the owned descriptor and attributes outlive synchronous pipe creation.
    unsafe {
        let mut descriptor: *mut c_void = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide_sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let descriptor = Local(descriptor);
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>())
                .map_err(io::Error::other)?,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        ServerOptions::new().create_with_security_attributes_raw(path, (&raw mut attributes).cast())
    }
}
