use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use vrcr_shared::console::{Component, Console};
use vrcr_shared::{legacy, wire};

use crate::hosts;
use crate::relay::ports::RelayPortManager;
use crate::relay::tls;

#[cfg(any(windows, target_os = "linux"))]
mod run;
#[cfg(any(windows, target_os = "linux"))]
pub use run::run;
#[cfg(any(test, windows, target_os = "linux"))]
mod setup;

pub const COMPONENT: &str = "watchdog";
pub const TOOLS_NOT_FOUND: &str = "<not found \u{2014} launch VRChat once>";
pub const CLOSE_WAIT: Duration = Duration::from_millis(4500);
pub const WRAPPER_HASHES: &str = "wrapper_hashes.txt";
pub const RELAY_HOST: &str = "localhost.youtube.com";
pub const STEP_BUDGETS: [(&str, u64); 9] = [
    ("terminal", 500),
    ("heartbeat", 500),
    ("hosts-ticker", 500),
    ("logmon", 1000),
    ("ipc", 3000),
    ("relay", 2000),
    ("relay-dispose", 500),
    ("mesh", 3000),
    ("resolve-cache", 1000),
];

pub fn step_budget(name: &str) -> Duration {
    STEP_BUDGETS
        .iter()
        .find(|(step, _)| *step == name)
        .map_or(Duration::from_millis(500), |(_, ms)| {
            Duration::from_millis(*ms)
        })
}

pub(crate) fn worker_thread_count() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(2)
        .clamp(2, 4)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Release,
    Nightly,
    Development,
}

impl Channel {
    pub fn parse(raw: Option<&str>) -> Channel {
        match raw.map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("release") => Channel::Release,
            Some(value) if value.eq_ignore_ascii_case("nightly") => Channel::Nightly,
            _ => Channel::Development,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Channel::Release => "release",
            Channel::Nightly => "nightly",
            Channel::Development => "dev",
        }
    }

    pub fn debug(self) -> bool {
        self != Channel::Release
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildInformation {
    pub version: String,
    pub sha: String,
    pub build_time: String,
    pub channel: Channel,
    pub development: bool,
    pub runtime: String,
}

impl BuildInformation {
    pub fn new(
        version: &str,
        sha: Option<&str>,
        build_time: Option<&str>,
        channel: Option<&str>,
        runtime: &str,
    ) -> BuildInformation {
        let known = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("<unknown>")
                .to_owned()
        };
        let channel = Channel::parse(channel);
        BuildInformation {
            version: version.to_owned(),
            sha: known(sha),
            build_time: known(build_time),
            channel,
            development: channel.debug(),
            runtime: runtime.to_owned(),
        }
    }

    pub fn channel_label(&self) -> Option<&'static str> {
        (self.channel != Channel::Release).then(|| self.channel.name())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildMode {
    AddHosts,
    RemoveHosts,
    TlsBootstrap,
    TlsRemove,
    TlsCheck,
}

pub fn child_mode(arguments: &[String]) -> Option<ChildMode> {
    match arguments.first()?.as_str() {
        hosts::ADD_ARGUMENT => Some(ChildMode::AddHosts),
        hosts::REMOVE_ARGUMENT => Some(ChildMode::RemoveHosts),
        tls::BOOTSTRAP_ARGUMENT => Some(ChildMode::TlsBootstrap),
        tls::REMOVE_ARGUMENT => Some(ChildMode::TlsRemove),
        tls::CHECK_ARGUMENT => Some(ChildMode::TlsCheck),
        _ => None,
    }
}

pub fn legacy_program_data_root(program_data_root: &Path) -> PathBuf {
    program_data_root.with_file_name(legacy::STATE_DIR_NAME)
}

pub trait InstanceMutex {
    fn try_acquire(&mut self) -> bool;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateError {
    AccessDenied,
    Other(String),
}

#[derive(Debug)]
pub enum Instance<Handle> {
    Acquired(Vec<Handle>),
    AlreadyRunning,
    Failed(String),
}

fn describe(error: CreateError) -> String {
    match error {
        CreateError::AccessDenied => "access denied".to_owned(),
        CreateError::Other(message) => message,
    }
}

fn create_pair<Handle>(
    create: &impl Fn(&str) -> Result<Handle, CreateError>,
) -> Result<(Handle, Handle, bool), String> {
    let primary = match create(wire::WATCHDOG_MUTEX) {
        Ok(message) => message,
        Err(CreateError::AccessDenied) => {
            let primary = create(wire::WATCHDOG_MUTEX_LOCAL).map_err(describe)?;
            let legacy = create(legacy::WATCHDOG_MUTEX_LOCAL).map_err(describe)?;
            return Ok((primary, legacy, true));
        }
        Err(CreateError::Other(text)) => return Err(text),
    };
    match create(legacy::WATCHDOG_MUTEX) {
        Ok(legacy) => Ok((primary, legacy, false)),
        Err(CreateError::AccessDenied) => {
            let legacy = create(legacy::WATCHDOG_MUTEX_LOCAL).map_err(describe)?;
            Ok((primary, legacy, true))
        }
        Err(CreateError::Other(text)) => Err(text),
    }
}

pub fn acquire_instance<Handle: InstanceMutex>(
    create: impl Fn(&str) -> Result<Handle, CreateError>,
) -> (Instance<Handle>, bool) {
    let (mut primary, mut legacy, local) = match create_pair(&create) {
        Ok(created) => created,
        Err(text) => return (Instance::Failed(text), false),
    };
    let acquired = primary.try_acquire();
    let legacy_acquired = legacy.try_acquire();
    if acquired && legacy_acquired {
        (Instance::Acquired(vec![primary, legacy]), local)
    } else {
        (Instance::AlreadyRunning, local)
    }
}

pub type ServerTls = Option<Arc<rustls::ServerConfig>>;

async fn start_on_current_port<Server, Start, Fut>(
    ports: &RelayPortManager,
    https_allowed: bool,
    tls_for: &impl Fn(u16) -> ServerTls,
    start: &Start,
    console: &Console,
) -> Result<(Server, &'static str), String>
where
    Start: Fn(u16, ServerTls) -> Fut,
    Fut: Future<Output = io::Result<Server>>,
{
    let port = ports.current_port();
    let tls = if https_allowed { tls_for(port) } else { None };
    let secure = tls.is_some();
    let scheme = if secure { "https" } else { "http" };
    ports.write_scheme_file(scheme);
    let ready = |scheme: &str| {
        console.log_success(
            Component::Relay,
            &format!("local video relay ready: {scheme}://{RELAY_HOST}:{port}"),
        );
    };
    let could_not_start = |error: &io::Error| {
        console.log_warn(
            Component::Relay,
            &format!("local video relay could not start on port {port}: {error}"),
        );
        error.to_string()
    };
    match start(port, tls).await {
        Ok(server) => {
            ready(scheme);
            Ok((server, scheme))
        }
        Err(error) if !secure => Err(could_not_start(&error)),
        Err(error) => {
            console.event(vrcr_shared::console::Notice::SecurePlaybackRetry);
            console.log_warn(
                Component::Relay,
                &format!("secure local video failed: {error} -- retrying local HTTP fallback."),
            );
            ports.write_scheme_file("http");
            match start(port, None).await {
                Ok(server) => {
                    ready("http");
                    Ok((server, "http"))
                }
                Err(error) => Err(could_not_start(&error)),
            }
        }
    }
}

pub async fn start_relay<Server, Start, Fut>(
    ports: &RelayPortManager,
    https_allowed: bool,
    tls_for: impl Fn(u16) -> ServerTls,
    start: Start,
    console: &Console,
) -> Option<(Server, &'static str)>
where
    Start: Fn(u16, ServerTls) -> Fut,
    Fut: Future<Output = io::Result<Server>>,
{
    let failure = match start_on_current_port(ports, https_allowed, &tls_for, &start, console).await
    {
        Ok(started) => return Some(started),
        Err(failure) => failure,
    };
    if ports.try_reserve_fresh_port(&failure)
        && let Ok(started) =
            start_on_current_port(ports, https_allowed, &tls_for, &start, console).await
    {
        return Some(started);
    }
    ports.delete_port_file();
    None
}

pub fn stage_wrapper_hashes(install_dir: &Path, state_root: &Path) -> io::Result<bool> {
    let source = install_dir.join("data").join(WRAPPER_HASHES);
    if !source.is_file() {
        return Ok(false);
    }
    fs::create_dir_all(state_root)?;
    fs::copy(&source, state_root.join(WRAPPER_HASHES))?;
    Ok(true)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeshSnapshot {
    pub connected: bool,
    pub server_protocol_version: i32,
    pub node: Option<String>,
    pub warp_active: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub mesh: Option<MeshSnapshot>,
    pub patch: Option<Option<String>>,
    pub ipc: bool,
    pub terminal: bool,
    pub shutdown_started: bool,
    pub fast_shutdown: bool,
}

fn cs_bool(flag: bool) -> &'static str {
    if flag { "True" } else { "False" }
}

pub fn snapshot_state(snapshot: &Snapshot) -> String {
    let mut output = String::new();
    match &snapshot.mesh {
        Some(mesh_snapshot) => {
            let _ = writeln!(
                output,
                "mesh:    connected={} server_protocol_version={} node={} warp_active={}",
                cs_bool(mesh_snapshot.connected),
                mesh_snapshot.server_protocol_version,
                mesh_snapshot.node.as_deref().unwrap_or("?"),
                mesh_snapshot.warp_active.map_or("?", cs_bool)
            );
        }
        None => output.push_str("mesh:    <not constructed>\n"),
    }
    match &snapshot.patch {
        Some(dir) => {
            let _ = writeln!(
                output,
                "patch:   vrcToolsDir={}",
                dir.as_deref().unwrap_or("<null>")
            );
        }
        None => output.push_str("patch:   <not constructed>\n"),
    }
    let state = |on: bool| if on { "<running>" } else { "<not constructed>" };
    let _ = writeln!(output, "ipc:     {}", state(snapshot.ipc));
    let _ = writeln!(output, "terminal: {}", state(snapshot.terminal));
    let _ = writeln!(
        output,
        "shutdown_started={} fast_shutdown={}",
        u8::from(snapshot.shutdown_started),
        cs_bool(snapshot.fast_shutdown)
    );
    output
}
