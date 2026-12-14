use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::legacy;

const MARKER_HEAD: &str = "VRCRESOLVER_WRAPPER_MARKER_v1:";
const MARKER_TAIL: &str = "6f2a9c41-8d5e-4b7a-a3c9-1e8f7d2b4a60";
pub const MAX_SCAN_BYTES: u64 = 16 * 1024 * 1024;
pub const OURS_SIZE_CEILING: u64 = 10 * 1024 * 1024;
const COOKIE_SEARCH_BYTES: u64 = 4096;
pub const COMPANY_NAME: &str = "RealWhyKnot";
pub const PRODUCT_NAME: &str = "VRCResolver";
pub const PYINSTALLER_COOKIE: &[u8] = b"MEI\x0C\x0B\x0A\x0B\x0E";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapperKind {
    Ours,
    VrcBundledYtDlp,
    Unknown,
}

pub fn marker() -> Vec<u8> {
    [MARKER_HEAD.as_bytes(), MARKER_TAIL.as_bytes()].concat()
}

pub fn looks_complete(path: &Path) -> bool {
    check_complete(path).unwrap_or(false)
}

fn check_complete(path: &Path) -> Option<bool> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let pe_offset = u64::from(u32::from_le_bytes(read_at(&mut file, length, 0x3C)?));
    if read_at::<4>(&mut file, length, pe_offset)? != *b"PE\0\0" {
        return Some(false);
    }
    let directories = match u16::from_le_bytes(read_at(&mut file, length, pe_offset + 24)?) {
        0x10B => pe_offset + 24 + 96,
        0x20B => pe_offset + 24 + 112,
        _ => return Some(false),
    };
    let security: [u8; 8] = read_at(&mut file, length, directories + 32)?;
    let cert_offset = u64::from(u32::from_le_bytes([
        security[0],
        security[1],
        security[2],
        security[3],
    ]));
    let cert_size = u64::from(u32::from_le_bytes([
        security[4],
        security[5],
        security[6],
        security[7],
    ]));
    if cert_size > 0 {
        return Some(cert_offset + cert_size == length);
    }
    let tail_len = length.min(COOKIE_SEARCH_BYTES);
    let mut tail = vec![0u8; usize::try_from(tail_len).ok()?];
    file.seek(SeekFrom::Start(length - tail_len)).ok()?;
    file.read_exact(&mut tail).ok()?;
    Some(find(&tail, PYINSTALLER_COOKIE))
}

fn read_at<const SIZE: usize>(file: &mut File, length: u64, offset: u64) -> Option<[u8; SIZE]> {
    if offset.checked_add(u64::try_from(SIZE).ok()?)? > length {
        return None;
    }
    let mut buffer = [0u8; SIZE];
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut buffer).ok()?;
    Some(buffer)
}

pub fn classify(path: &Path, known_hashes: Option<&Path>) -> WrapperKind {
    let Ok(meta) = fs::metadata(path) else {
        return WrapperKind::Unknown;
    };
    if !meta.is_file() {
        return WrapperKind::Unknown;
    }
    let size = meta.len();
    if size <= MAX_SCAN_BYTES && contains_marker(path) {
        return WrapperKind::Ours;
    }
    if let Some(information) = version::query(path)
        && information.company.as_deref() == Some(COMPANY_NAME)
        && matches!(
            information.product.as_deref(),
            Some(PRODUCT_NAME | legacy::PRODUCT_NAME)
        )
    {
        return WrapperKind::Ours;
    }
    if let Some(list) = known_hashes.filter(|path| path.is_file())
        && sha256_hex(path).is_some_and(|sha| known_hash_list_contains(list, &sha))
    {
        return WrapperKind::Ours;
    }
    if size > OURS_SIZE_CEILING {
        WrapperKind::VrcBundledYtDlp
    } else {
        WrapperKind::Unknown
    }
}

pub fn contains_marker(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SCAN_BYTES {
        return false;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    find(&bytes, &marker()) || find(&bytes, &legacy::wrapper_marker())
}

pub fn sha256_hex(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Some(hex::encode(hasher.finalize()))
}

pub fn known_hash_list_contains(list: &Path, sha256: &str) -> bool {
    let Ok(text) = fs::read_to_string(list) else {
        return false;
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .any(|line| {
            line.split(' ')
                .next()
                .is_some_and(|head| head.eq_ignore_ascii_case(sha256))
        })
}

fn find(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && memchr::memmem::find(hay, needle).is_some()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionInformation {
    pub company: Option<String>,
    pub product: Option<String>,
    pub file_version: Option<String>,
}

#[cfg(windows)]
pub mod version {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };

    use super::VersionInformation;

    fn wide(as_ref: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        as_ref
            .as_ref()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn query_raw<'block>(block: &'block [u8], query_path: &str) -> Option<&'block [u8]> {
        let wide_query = wide(query_path);
        let mut pointer: *mut c_void = std::ptr::null_mut();
        let mut len: u32 = 0;
        // SAFETY: block came from GetFileVersionInfoW, the query path is NUL-terminated, and both outputs are writable.
        let ok = unsafe {
            VerQueryValueW(
                block.as_ptr().cast(),
                wide_query.as_ptr(),
                &mut pointer,
                &mut len,
            )
        };
        if ok == 0 || pointer.is_null() {
            return None;
        }
        returned_bytes(block, pointer.addr(), None)
    }

    fn returned_bytes(block: &[u8], address: usize, length: Option<usize>) -> Option<&[u8]> {
        let offset = address.checked_sub(block.as_ptr().addr())?;
        let tail = block.get(offset..)?;
        match length {
            Some(length) => tail.get(..length),
            None => Some(tail),
        }
    }

    fn query_string(block: &[u8], language: &str, key: &str) -> Option<String> {
        let raw = query_raw(block, &format!("\\StringFileInfo\\{language}\\{key}"))?;
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| u16::from_le_bytes(*bytes))
            .take_while(|number| *number != 0)
            .collect();
        let text = String::from_utf16_lossy(&units);
        (!text.is_empty()).then_some(text)
    }

    fn languages(block: &[u8]) -> Vec<String> {
        let mut output = Vec::new();
        let wide_query = wide("\\VarFileInfo\\Translation");
        let mut pointer: *mut c_void = std::ptr::null_mut();
        let mut len: u32 = 0;
        // SAFETY: block came from GetFileVersionInfoW, the query path is NUL-terminated, and both outputs are writable.
        let ok = unsafe {
            VerQueryValueW(
                block.as_ptr().cast(),
                wide_query.as_ptr(),
                &mut pointer,
                &mut len,
            )
        };
        if ok != 0
            && !pointer.is_null()
            && let Ok(length) = usize::try_from(len)
            && let Some(raw) = returned_bytes(block, pointer.addr(), Some(length))
        {
            for [language_low, language_high, page_low, page_high] in raw.as_chunks::<4>().0 {
                let language = u16::from_le_bytes([*language_low, *language_high]);
                let code_page = u16::from_le_bytes([*page_low, *page_high]);
                output.push(format!("{language:04X}{code_page:04X}"));
            }
        }
        for fallback in ["040904B0", "040904E4", "04090000"] {
            if !output.iter().any(|line| line == fallback) {
                output.push(fallback.to_owned());
            }
        }
        output
    }

    pub fn query(path: &Path) -> Option<VersionInformation> {
        let name = wide(path.as_os_str());
        let mut handle = 0u32;
        // SAFETY: name is a live NUL-terminated path and handle is a writable output value.
        let size = unsafe { GetFileVersionInfoSizeW(name.as_ptr(), &mut handle) };
        if size == 0 {
            return None;
        }
        let mut block = vec![0u8; usize::try_from(size).ok()?];
        // SAFETY: name is NUL-terminated and block provides size writable bytes for the version resource.
        let ok = unsafe { GetFileVersionInfoW(name.as_ptr(), 0, size, block.as_mut_ptr().cast()) };
        if ok == 0 {
            return None;
        }
        let langs = languages(&block);
        let pick = |key: &str| {
            langs
                .iter()
                .find_map(|line| query_string(&block, line, key))
        };
        Some(VersionInformation {
            company: pick("CompanyName"),
            product: pick("ProductName"),
            file_version: pick("FileVersion"),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::returned_bytes;

        #[test]
        fn returned_version_ranges_must_fit_the_owned_resource() {
            let block = [1, 2, 3, 4];
            let start = block.as_ptr().addr();
            assert_eq!(
                returned_bytes(&block, start + 1, Some(2)),
                Some(&block[1..3])
            );
            assert_eq!(returned_bytes(&block, start + 1, None), Some(&block[1..]));
            assert_eq!(returned_bytes(&block, start - 1, Some(1)), None);
            assert_eq!(returned_bytes(&block, start + 5, Some(0)), None);
            assert_eq!(returned_bytes(&block, start + 1, Some(usize::MAX)), None);
            assert_eq!(returned_bytes(&block, start + 3, Some(2)), None);
        }
    }
}

#[cfg(not(windows))]
pub mod version {
    use std::path::Path;

    use super::VersionInformation;

    pub fn query(_path: &Path) -> Option<VersionInformation> {
        None
    }
}
