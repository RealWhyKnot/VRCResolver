use std::fs;
use std::io::{self, IsTerminal as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use super::{Elevated, MachineStore};

const CERT_FILENAME: &str = "vrcresolver-localhost.crt";
const POLL_STEP: Duration = Duration::from_millis(50);

struct TrustStoreLocation {
    directory: &'static str,
    refresh_program: &'static str,
    refresh_arguments: &'static [&'static str],
}

const TRUST_STORES: [TrustStoreLocation; 4] = [
    TrustStoreLocation {
        directory: "/etc/ca-certificates/trust-source/anchors",
        refresh_program: "trust",
        refresh_arguments: &["extract-compat"],
    },
    TrustStoreLocation {
        directory: "/etc/pki/ca-trust/source/anchors",
        refresh_program: "update-ca-trust",
        refresh_arguments: &["extract"],
    },
    TrustStoreLocation {
        directory: "/usr/local/share/ca-certificates",
        refresh_program: "update-ca-certificates",
        refresh_arguments: &[],
    },
    TrustStoreLocation {
        directory: "/etc/pki/trust/anchors",
        refresh_program: "update-ca-certificates",
        refresh_arguments: &[],
    },
];

pub use super::linux_seal::{dpapi_protect, dpapi_unprotect};

pub fn machine_store_certs(store: MachineStore) -> io::Result<Vec<Vec<u8>>> {
    if store != MachineStore::Root {
        return Ok(Vec::new());
    }
    let mut certs = Vec::new();
    for location in &TRUST_STORES {
        let path = Path::new(location.directory).join(CERT_FILENAME);
        if let Ok(text) = fs::read_to_string(&path)
            && let Some(der) = pem_to_der(&text)
        {
            certs.push(der);
        }
    }
    Ok(certs)
}

pub fn machine_store_add(store: MachineStore, der: &[u8]) -> io::Result<()> {
    if store != MachineStore::Root {
        return Ok(());
    }
    let location = detect_trust_store().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "no supported Linux CA trust directory was found",
        )
    })?;
    let pem = der_to_pem(der);
    let path = Path::new(location.directory).join(CERT_FILENAME);
    fs::write(&path, pem)?;
    refresh_trust_store(location)
}

pub fn machine_store_remove(
    store: MachineStore,
    remove: &dyn Fn(&[u8]) -> bool,
) -> io::Result<usize> {
    if store != MachineStore::Root {
        return Ok(0);
    }
    let mut removed = 0usize;
    let mut refreshed_any = false;
    let mut last_error: Option<io::Error> = None;
    for location in &TRUST_STORES {
        let path = Path::new(location.directory).join(CERT_FILENAME);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let should_remove = pem_to_der(&text).is_none_or(|der| remove(&der));
        if should_remove {
            if let Err(error) = fs::remove_file(&path) {
                last_error = Some(error);
                continue;
            }
            removed += 1;
            match refresh_trust_store(location) {
                Ok(()) => refreshed_any = true,
                Err(error) => last_error = Some(error),
            }
        }
    }
    if let Some(error) = last_error {
        return Err(error);
    }
    if removed > 0 && !refreshed_any {
        return Err(io::Error::other("CA trust refresh did not run"));
    }
    Ok(removed)
}

fn detect_trust_store() -> Option<&'static TrustStoreLocation> {
    TRUST_STORES
        .iter()
        .find(|location| Path::new(location.directory).is_dir())
}

fn refresh_trust_store(location: &TrustStoreLocation) -> io::Result<()> {
    let status = Command::new(location.refresh_program)
        .args(location.refresh_arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} exited with {}",
            location.refresh_program,
            status.code().unwrap_or(1)
        )))
    }
}

fn der_to_pem(der: &[u8]) -> String {
    let encoded = STANDARD.encode(der);
    let mut output = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        if let Ok(line) = std::str::from_utf8(chunk) {
            output.push_str(line);
            output.push('\n');
        }
    }
    output.push_str("-----END CERTIFICATE-----\n");
    output
}

fn pem_to_der(pem: &str) -> Option<Vec<u8>> {
    let mut body = String::new();
    let mut inside = false;
    for raw_line in pem.lines() {
        let line = raw_line.trim();
        if line == "-----BEGIN CERTIFICATE-----" {
            inside = true;
            continue;
        }
        if line == "-----END CERTIFICATE-----" {
            break;
        }
        if inside {
            body.push_str(line);
        }
    }
    if body.is_empty() {
        return None;
    }
    STANDARD.decode(body).ok()
}

pub fn run_elevated(executable: &Path, argument: &str, timeout: Duration) -> Elevated {
    let arguments: Vec<&str> = argument.split_whitespace().collect();
    // SAFETY: geteuid is a thread-safe POSIX call requiring no arguments.
    let is_root = unsafe { libc::geteuid() == 0 };
    if is_root {
        return run_with_timeout(Command::new(executable).args(&arguments), timeout, false);
    }

    let has_gui = std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty());
    if has_gui && command_in_path("pkexec").is_some() {
        let mut command = Command::new("pkexec");
        command.arg(executable).args(&arguments);
        return run_with_timeout(&mut command, timeout, true);
    }
    if io::stdin().is_terminal() && command_in_path("sudo").is_some() {
        let mut command = Command::new("sudo");
        command.arg("--").arg(executable).args(&arguments);
        return run_with_timeout(&mut command, timeout, false);
    }
    if command_in_path("pkexec").is_some() {
        let mut command = Command::new("pkexec");
        command.arg(executable).args(&arguments);
        return run_with_timeout(&mut command, timeout, true);
    }
    Elevated::Failed("neither pkexec nor interactive sudo is available".to_owned())
}

fn command_in_path(name: &str) -> Option<PathBuf> {
    let path_value = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_value) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn run_with_timeout(command: &mut Command, timeout: Duration, is_pkexec: bool) -> Elevated {
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Elevated::Failed(error.to_string()),
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status
                    .code()
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(1);
                if is_pkexec && (code == 126 || code == 127) {
                    return Elevated::Declined;
                }
                return Elevated::Exited(code);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Elevated::TimedOut;
                }
                std::thread::sleep(POLL_STEP);
            }
            Err(error) => return Elevated::Failed(error.to_string()),
        }
    }
}
