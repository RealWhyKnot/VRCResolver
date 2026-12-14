use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rcgen::{
    CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, SanType, date_time_ymd,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha1::{Digest, Sha1};
use vrcr_shared::console::{Component, Console};
use vrcr_shared::legacy;
use vrcr_shared::logutil::UtcStamp;
use vrcr_shared::trust_gateway::GATEWAY_HOST;
use vrcr_shared::windows::{Elevated, MachineStore};
use x509_parser::extensions::GeneralName;

use crate::clock::Now;
use crate::maintenance::SetupError;

pub use vrcr_shared::relay_tls::{
    BOOTSTRAP_ARGUMENT, CHECK_ARGUMENT, CHECK_CLEAN, CHECK_NEEDS_REMOVAL, REMOVE_ARGUMENT,
};

pub const CERT_FILE: &str = "relay_tls_cert.der";
pub const KEY_FILE: &str = "relay_tls_key.bin";
pub const LEGACY_PORTS_FILE: &str = "localhost-youtube-relay-ports.txt";
pub const LEGACY_PFX_FILE: &str = "localhost-youtube-relay.pfx";
pub const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(60);

const DAY: Duration = Duration::from_secs(86_400);
const MIN_REMAINING: Duration = Duration::from_secs(30 * 86_400);
const VALIDITY_DAYS: u64 = 5 * 365 + 1;

pub trait TlsHost: Send + Sync {
    fn store_certs(&self, store: MachineStore) -> io::Result<Vec<Vec<u8>>>;
    fn store_add(&self, store: MachineStore, der: &[u8]) -> io::Result<()>;
    fn store_remove(
        &self,
        store: MachineStore,
        remove: &dyn Fn(&[u8]) -> bool,
    ) -> io::Result<usize>;
    fn protect(&self, data: &[u8]) -> io::Result<Vec<u8>>;
    fn unprotect(&self, data: &[u8]) -> io::Result<Vec<u8>>;
    fn elevate(&self, arguments: &str) -> Elevated;
    fn delete_legacy_binding(&self, port: u16) -> io::Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertMaterial {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertFacts {
    pub ours: bool,
    pub ca: bool,
    pub server_authentication_only: bool,
    pub not_before: i64,
    pub not_after: i64,
    pub dns_names: Vec<String>,
    pub ips: Vec<IpAddr>,
}

pub fn valid_port(port: u16) -> bool {
    port > 1024
}

pub fn disabled_by_env() -> bool {
    disabled_value(legacy::env_with_fallback("DISABLE_LOCAL_RELAY_HTTPS").as_deref())
}

pub fn disabled_value(value: Option<&str>) -> bool {
    matches!(value, Some(value) if value == "1" || value.eq_ignore_ascii_case("true"))
}

pub struct RelayTls<'host> {
    host: &'host dyn TlsHost,
    state_dir: PathBuf,
    console: Console,
    now: Now,
    disabled: bool,
    approve: &'host dyn Fn() -> bool,
}

impl<'host> RelayTls<'host> {
    pub fn new(
        host: &'host dyn TlsHost,
        state_dir: &Path,
        console: Console,
        now: Now,
    ) -> RelayTls<'host> {
        RelayTls {
            host,
            state_dir: state_dir.to_path_buf(),
            console,
            now,
            disabled: disabled_by_env(),
            approve: &|| true,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> RelayTls<'host> {
        self.disabled = disabled;
        self
    }

    #[cfg(any(test, windows, target_os = "linux"))]
    pub(crate) fn with_permission(mut self, approve: &'host dyn Fn() -> bool) -> Self {
        self.approve = approve;
        self
    }

    pub fn ensure_ready(&self, port: u16) -> Option<Arc<rustls::ServerConfig>> {
        self.setup_ready(port).ok().flatten()
    }

    pub(crate) fn setup_ready(
        &self,
        port: u16,
    ) -> Result<Option<Arc<rustls::ServerConfig>>, SetupError> {
        if self.disabled || !valid_port(port) {
            return Ok(None);
        }
        let (material, _) = self.ensure_trust(port, false)?;
        self.config(&material).map(Some).ok_or(SetupError::Failed)
    }

    #[cfg(any(test, windows, target_os = "linux"))]
    pub(crate) fn repair_trust(&self, port: u16) -> Result<bool, SetupError> {
        if self.disabled {
            return Ok(false);
        }
        if !valid_port(port) {
            return match self.trust_missing() {
                Ok(false) => Ok(false),
                _ => Err(SetupError::Failed),
            };
        }
        self.ensure_trust(port, true).map(|(_, changed)| changed)
    }

    #[cfg(any(test, windows, target_os = "linux"))]
    pub(crate) fn trust_missing(&self) -> io::Result<bool> {
        if self.disabled {
            return Ok(false);
        }
        match fs::read(self.state_dir.join(CERT_FILE)) {
            Ok(cert) => self.trusted(&thumbprint(&cert)).map(|trusted| !trusted),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
        }
    }

    fn ensure_trust(&self, port: u16, repair: bool) -> Result<(CertMaterial, bool), SetupError> {
        let material = self.load_or_create(repair).ok_or(SetupError::Failed)?;
        let thumb = thumbprint(&material.cert_der);
        match self.trusted(&thumb) {
            Ok(true) => return Ok((material, false)),
            Ok(false) => {}
            Err(error) => {
                self.console.log_warn(
                    Component::Relay,
                    &format!("HTTPS readiness check failed: {error}"),
                );
                if repair {
                    return Err(SetupError::Failed);
                }
            }
        }
        if !valid_port(port) {
            return Err(SetupError::Failed);
        }
        let arguments = format!(
            "{BOOTSTRAP_ARGUMENT} {port} {}",
            hex::encode(&material.cert_der)
        );
        let outcome = if (self.approve)() {
            self.host.elevate(&arguments)
        } else {
            Elevated::Declined
        };
        match outcome {
            Elevated::Exited(0) => {}
            Elevated::Exited(_) => {
                if !repair {
                    self.console
                        .event(vrcr_shared::console::Notice::SecureSetupIncomplete);
                }
                return Err(SetupError::Failed);
            }
            Elevated::Declined => {
                if !repair {
                    self.console
                        .event(vrcr_shared::console::Notice::SecurePermissionDeclined);
                }
                self.console.log_write(
                    Component::Relay,
                    "Permission declined. Secure video was left off.",
                );
                return Err(SetupError::Declined);
            }
            Elevated::TimedOut => {
                if !repair {
                    self.console
                        .event(vrcr_shared::console::Notice::SecureSetupSlow);
                }
                self.console.log_warn(
                    Component::Relay,
                    "HTTPS elevation child still running after 60s -- falling back to HTTP.",
                );
                return Err(SetupError::Failed);
            }
            Elevated::Failed(text) => {
                if !repair {
                    self.console
                        .event(vrcr_shared::console::Notice::SecureSetupLaunchFailed);
                }
                self.console
                    .log_warn(Component::Relay, &format!("HTTPS elevation error: {text}"));
                return Err(SetupError::Failed);
            }
        }
        match self.trusted(&thumb) {
            Ok(true) => {
                self.console.log_write(
                    Component::Relay,
                    &format!("HTTPS ready for localhost.youtube.com:{port}"),
                );
                return Ok((material, true));
            }
            Ok(false) => {}
            Err(error) => self.console.log_warn(
                Component::Relay,
                &format!("HTTPS verification failed after elevation: {error}"),
            ),
        }
        if !repair {
            self.console
                .event(vrcr_shared::console::Notice::SecureSetupIncomplete);
        }
        self.console.log_warn(
            Component::Relay,
            "HTTPS setup did not complete; falling back to HTTP relay.",
        );
        Err(SetupError::Failed)
    }

    fn config(&self, material: &CertMaterial) -> Option<Arc<rustls::ServerConfig>> {
        match server_config(material) {
            Ok(server_config) => Some(server_config),
            Err(text) => {
                self.console
                    .event(vrcr_shared::console::Notice::CertificateReadFailed);
                self.console.log_warn(
                    Component::Relay,
                    &format!("HTTPS certificate could not be loaded: {text}"),
                );
                None
            }
        }
    }

    fn trusted(&self, thumb: &str) -> io::Result<bool> {
        Ok(self
            .host
            .store_certs(MachineStore::Root)?
            .iter()
            .any(|der| thumbprint(der) == thumb))
    }

    pub fn load(&self) -> Option<CertMaterial> {
        let cert_der = fs::read(self.state_dir.join(CERT_FILE)).ok()?;
        let sealed = fs::read(self.state_dir.join(KEY_FILE)).ok()?;
        let key_der = self.host.unprotect(&sealed).ok()?;
        let facts = inspect(&cert_der).ok()?;
        if !usable(&facts, (self.now)()) {
            return None;
        }
        let material = CertMaterial { cert_der, key_der };
        server_config(&material).ok()?;
        Some(material)
    }

    fn load_or_create(&self, require_saved: bool) -> Option<CertMaterial> {
        if let Some(cert_material) = self.load() {
            return Some(cert_material);
        }
        let material = match generate((self.now)()) {
            Ok(cert_material) => cert_material,
            Err(text) => {
                if !require_saved {
                    self.console
                        .event(vrcr_shared::console::Notice::CertificateCreateFailed);
                }
                self.console.log_warn(
                    Component::Relay,
                    &format!("HTTPS certificate could not be created: {text}"),
                );
                return None;
            }
        };
        if let Err(error) = self.save(&material) {
            if !require_saved {
                self.console
                    .event(vrcr_shared::console::Notice::CertificateSaveFailed);
            }
            self.console.log_warn(
                Component::Relay,
                &format!("HTTPS certificate could not be saved: {error}"),
            );
            if require_saved {
                return None;
            }
        }
        Some(material)
    }

    fn save(&self, material: &CertMaterial) -> io::Result<()> {
        fs::create_dir_all(&self.state_dir)?;
        let sealed = self.host.protect(&material.key_der)?;
        write_atomic(&self.state_dir.join(KEY_FILE), &sealed)?;
        write_atomic(&self.state_dir.join(CERT_FILE), &material.cert_der)
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut temporary_directory = path.as_os_str().to_owned();
    temporary_directory.push(".tmp");
    let temporary_directory = PathBuf::from(temporary_directory);
    fs::write(&temporary_directory, data)?;
    fs::rename(&temporary_directory, path)
}

pub struct ChildPaths {
    pub state_dir: PathBuf,
    pub program_data_root: PathBuf,
    pub legacy_program_data_root: PathBuf,
}

pub fn run_bootstrap(
    arguments: &[String],
    host: &dyn TlsHost,
    paths: &ChildPaths,
    console: &Console,
    now: SystemTime,
) -> i32 {
    let port_ok = arguments
        .first()
        .and_then(|part| part.trim().parse::<u16>().ok())
        .is_some_and(valid_port);
    if !port_ok {
        console.event(vrcr_shared::console::Notice::SecurePortInvalid);
        console.log_error(Component::Relay, "HTTPS setup failed: invalid port.");
        return 2;
    }
    let der = match arguments.get(1).map(|host| hex::decode(host.trim())) {
        Some(Ok(der)) => der,
        _ => {
            console.event(vrcr_shared::console::Notice::CertificateInvalid);
            console.log_error(Component::Relay, "HTTPS setup failed: invalid certificate.");
            return 2;
        }
    };
    if let Err(text) = validate_for_trust(&der, now) {
        console.event(vrcr_shared::console::Notice::SecureSetupFailed);
        console.log_error(Component::Relay, &format!("HTTPS setup failed: {text}"));
        return 2;
    }
    let keep = thumbprint(&der);
    let trusted = host.store_add(MachineStore::Root, &der).and_then(|()| {
        host.store_remove(MachineStore::Root, &|bytes| {
            is_ours(bytes) && thumbprint(bytes) != keep
        })
    });
    if let Err(error) = trusted {
        console.event(vrcr_shared::console::Notice::SecureSetupFailed);
        console.log_error(Component::Relay, &format!("HTTPS setup failed: {error}"));
        return 1;
    }
    if let Err(error) = host.store_remove(MachineStore::My, &is_ours) {
        console.event(vrcr_shared::console::Notice::OldCertificateRemoveFailed);
        console.log_warn(
            Component::Relay,
            &format!("HTTPS setup could not remove the old personal certificate: {error}"),
        );
    }
    for position in legacy_ports(paths) {
        let _ = host.delete_legacy_binding(position);
    }
    let _ = remove_file_if_present(&paths.program_data_root.join(LEGACY_PFX_FILE));
    0
}

pub fn needs_removal(host: &dyn TlsHost, paths: &ChildPaths) -> bool {
    let legacy_files = [
        paths.program_data_root.join(LEGACY_PFX_FILE),
        paths.program_data_root.join(LEGACY_PORTS_FILE),
    ];
    if legacy_files.iter().any(|path| path.exists()) || paths.legacy_program_data_root.is_dir() {
        return true;
    }
    [MachineStore::My, MachineStore::Root]
        .into_iter()
        .any(|store| {
            host.store_certs(store)
                .map_or(true, |certs| certs.iter().any(|bytes| is_ours(bytes)))
        })
}

pub fn run_check(host: &dyn TlsHost, paths: &ChildPaths) -> i32 {
    if needs_removal(host, paths) {
        CHECK_NEEDS_REMOVAL
    } else {
        CHECK_CLEAN
    }
}

pub fn run_remove(host: &dyn TlsHost, paths: &ChildPaths, console: &Console) -> i32 {
    let mut errors = 0;
    for port in legacy_ports(paths) {
        if let Err(error) = host.delete_legacy_binding(port) {
            errors += 1;
            console.event(vrcr_shared::console::Notice::OldConnectionRemoveFailed);
            console.log_warn(
                Component::Relay,
                &format!("HTTPS cleanup could not remove sslcert for port {port}: {error}"),
            );
        }
    }
    let mut step = |result: io::Result<()>, what: &str| {
        if let Err(error) = result {
            errors += 1;
            console.event(vrcr_shared::console::Notice::SecureCleanupFailed);
            console.log_warn(
                Component::Relay,
                &format!("HTTPS cleanup could not {what}: {error}"),
            );
        }
    };
    step(
        host.store_remove(MachineStore::My, &is_ours).map(drop),
        "remove personal certificate",
    );
    step(
        host.store_remove(MachineStore::Root, &is_ours).map(drop),
        "remove trusted root certificate",
    );
    step(
        remove_file_if_present(&paths.program_data_root.join(LEGACY_PFX_FILE)),
        "delete legacy certificate file",
    );
    step(
        remove_file_if_present(&paths.program_data_root.join(LEGACY_PORTS_FILE)),
        "delete ports file",
    );
    step(
        remove_file_if_present(&paths.state_dir.join(KEY_FILE)),
        "delete certificate key",
    );
    step(
        remove_file_if_present(&paths.state_dir.join(CERT_FILE)),
        "delete certificate file",
    );
    if fs::read_dir(&paths.program_data_root).is_ok_and(|mut read_dir| read_dir.next().is_none()) {
        let _ = fs::remove_dir(&paths.program_data_root);
    }
    if paths.legacy_program_data_root.is_dir() {
        let _ = fs::remove_dir_all(&paths.legacy_program_data_root);
    }
    i32::from(errors != 0)
}

fn remove_file_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

pub fn legacy_ports(paths: &ChildPaths) -> Vec<u16> {
    let parse = |text: &str| {
        text.trim()
            .parse::<u16>()
            .ok()
            .filter(|position| valid_port(*position))
    };
    let mut ports = Vec::new();
    for name in ["relay_last_port.txt", "relay_port.txt"] {
        if let Some(position) = fs::read_to_string(paths.state_dir.join(name))
            .ok()
            .as_deref()
            .and_then(parse)
        {
            ports.push(position);
        }
    }
    if let Ok(text) = fs::read_to_string(paths.program_data_root.join(LEGACY_PORTS_FILE)) {
        ports.extend(text.lines().filter_map(parse));
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

#[cfg(any(windows, target_os = "linux"))]
pub struct WindowsTlsHost {
    executable: PathBuf,
}

#[cfg(any(windows, target_os = "linux"))]
impl WindowsTlsHost {
    pub fn current() -> io::Result<WindowsTlsHost> {
        Ok(WindowsTlsHost {
            executable: std::env::current_exe()?,
        })
    }
}

#[cfg(any(windows, target_os = "linux"))]
impl TlsHost for WindowsTlsHost {
    fn store_certs(&self, store: MachineStore) -> io::Result<Vec<Vec<u8>>> {
        vrcr_shared::windows::machine_store_certs(store)
    }

    fn store_add(&self, store: MachineStore, der: &[u8]) -> io::Result<()> {
        vrcr_shared::windows::machine_store_add(store, der)
    }

    fn store_remove(
        &self,
        store: MachineStore,
        remove: &dyn Fn(&[u8]) -> bool,
    ) -> io::Result<usize> {
        vrcr_shared::windows::machine_store_remove(store, remove)
    }

    fn protect(&self, data: &[u8]) -> io::Result<Vec<u8>> {
        vrcr_shared::windows::dpapi_protect(data)
    }

    fn unprotect(&self, data: &[u8]) -> io::Result<Vec<u8>> {
        vrcr_shared::windows::dpapi_unprotect(data)
    }

    fn elevate(&self, arguments: &str) -> Elevated {
        vrcr_shared::windows::run_elevated(&self.executable, arguments, BOOTSTRAP_TIMEOUT)
    }

    fn delete_legacy_binding(&self, port: u16) -> io::Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let mut child = std::process::Command::new("netsh")
                .args([
                    "http",
                    "delete",
                    "sslcert",
                    &format!("ipport=127.0.0.1:{port}"),
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(0x0800_0000)
                .spawn()?;
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            loop {
                if child.try_wait()?.is_some() {
                    return Ok(());
                }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "netsh timed out"));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        #[cfg(not(windows))]
        {
            let _ = port;
            Ok(())
        }
    }
}

mod certificates;
pub use certificates::*;
