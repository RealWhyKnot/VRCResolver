use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use vrcr_shared::console::{Component, Console};
use vrcr_shared::log::Log;
use vrcr_shared::logutil::sanitize_for_console;
use vrcr_shared::windows::MediaFoundation;
use vrcr_shared::wire::EXTENSION_BACKED_VIDEO_CODECS;

pub const PER_CODEC_TIMEOUT: Duration = Duration::from_secs(60);
pub const APPX_TIMEOUT: Duration = Duration::from_secs(10);
pub const TRANSIENT_RETRY_WINDOW: Duration = Duration::from_secs(24 * 3600);
pub const PERMANENT_RETRY_WINDOW: Duration = Duration::from_secs(7 * 24 * 3600);
pub const STATE_FILE: &str = "codec-state.json";
const WINGET_OUTPUT_CAP: usize = 8 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const FAIL_WINGET_MISSING: &str = "winget_missing";
pub const FAIL_NOT_ENTITLED: &str = "not_entitled";
pub const FAIL_NOT_FOUND: &str = "not_found";
pub const FAIL_SOURCE_UNAVAILABLE: &str = "msstore_source_unavailable";
pub const FAIL_TIMEOUT: &str = "timeout";
pub const FAIL_UNVERIFIED_INSTALL: &str = "install_unverified";
pub const FAIL_UNKNOWN: &str = "unknown";

pub const STATUS_INSTALLED: &str = "installed";
pub const STATUS_FAILED: &str = "failed";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Codec {
    pub name: &'static str,
    pub package: &'static str,
    pub probe: &'static str,
    pub store_ids: &'static [&'static str],
}

pub const REQUIRED: [Codec; 3] = [
    Codec {
        name: "AV1 Video Extension",
        package: "Microsoft.AV1VideoExtension",
        probe: "av1",
        store_ids: &["9MVZQVXJBQ9V"],
    },
    Codec {
        name: "HEVC Video Extensions",
        package: "Microsoft.HEVCVideoExtension",
        probe: "h265",
        store_ids: &["9NMZLZ57R3T7", "9N4WGH0Z6VHQ"],
    },
    Codec {
        name: "VP9 Video Extensions",
        package: "Microsoft.VP9VideoExtensions",
        probe: "vp9",
        store_ids: &["9N4D0MSV0403"],
    },
];

pub fn fourcc(codec: &str) -> Option<u32> {
    let tag: &[u8; 4] = match codec {
        "h265" => b"HEVC",
        "vp9" => b"VP90",
        "av1" => b"AV01",
        _ => return None,
    };
    Some(u32::from_le_bytes(*tag))
}

pub fn probe_decoder(codec: &str) -> Option<bool> {
    let tag = fourcc(codec)?;
    MediaFoundation::start()?.has_video_decoder(tag)
}

pub fn probe_all() -> Option<Vec<String>> {
    let media_foundation = MediaFoundation::start()?;
    Some(
        EXTENSION_BACKED_VIDEO_CODECS
            .iter()
            .filter(|text| {
                fourcc(text).and_then(|ticks| media_foundation.has_video_decoder(ticks))
                    == Some(true)
            })
            .map(|text| (*text).to_owned())
            .collect(),
    )
}

pub fn describe_probe(result: Option<&[String]>) -> String {
    match result {
        None => "unavailable".to_owned(),
        Some([]) => "none".to_owned(),
        Some(list) => list.join(","),
    }
}

pub type Probe = Arc<dyn Fn() -> Option<Vec<String>> + Send + Sync>;

pub struct CodecCapabilities {
    verified: Mutex<Option<Vec<String>>>,
    probe: Probe,
    log: Log,
}

impl CodecCapabilities {
    pub fn new(probe: Probe, log: Log) -> CodecCapabilities {
        CodecCapabilities {
            verified: Mutex::new(None),
            probe,
            log,
        }
    }

    pub fn system(log: Log) -> CodecCapabilities {
        CodecCapabilities::new(Arc::new(probe_all), log)
    }

    pub fn verified(&self) -> Option<Vec<String>> {
        self.verified
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn refresh(&self) {
        let result = (self.probe)();
        self.log.line(&format!(
            "[codec] capability probe: {}",
            describe_probe(result.as_deref())
        ));
        *self
            .verified
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = result;
    }
}

pub fn is_transient(failure_class: &str) -> bool {
    matches!(
        failure_class,
        FAIL_TIMEOUT | FAIL_UNVERIFIED_INSTALL | FAIL_UNKNOWN
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WingetResult {
    pub launched: bool,
    pub timed_out: bool,
    pub exit_code: i32,
    pub output: String,
}

impl WingetResult {
    pub fn not_launched() -> WingetResult {
        WingetResult {
            launched: false,
            timed_out: false,
            exit_code: -1,
            output: String::new(),
        }
    }

    pub fn timed_out() -> WingetResult {
        WingetResult {
            launched: true,
            timed_out: true,
            exit_code: -1,
            output: String::new(),
        }
    }

    pub fn exited(exit_code: i32, output: &str) -> WingetResult {
        WingetResult {
            launched: true,
            timed_out: false,
            exit_code,
            output: output.to_owned(),
        }
    }
}

pub fn classify_winget_failure(result: &WingetResult) -> &'static str {
    if !result.launched {
        return FAIL_WINGET_MISSING;
    }
    if result.timed_out {
        return FAIL_TIMEOUT;
    }
    let body = result.output.to_lowercase();
    if body.contains("no package found") {
        return FAIL_NOT_FOUND;
    }
    if ["purchase", "not owned", "entitlement"]
        .iter()
        .any(|text| body.contains(text))
    {
        return FAIL_NOT_ENTITLED;
    }
    if body.contains("source")
        && ["disabled", "agreement", "blocked"]
            .iter()
            .any(|text| body.contains(text))
    {
        return FAIL_SOURCE_UNAVAILABLE;
    }
    FAIL_UNKNOWN
}

mod iso_time {
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde::{Deserialize, Deserializer, Serializer};
    use vrcr_shared::logutil::{iso8601_utc, parse_iso8601_utc};

    pub(super) fn serialize<TimeSerializer: Serializer>(
        time: &SystemTime,
        text: TimeSerializer,
    ) -> Result<TimeSerializer::Ok, TimeSerializer::Error> {
        text.serialize_str(&iso8601_utc(*time))
    }

    pub(super) fn deserialize<'de, TimeDeserializer: Deserializer<'de>>(
        delta: TimeDeserializer,
    ) -> Result<SystemTime, TimeDeserializer::Error> {
        let raw = Option::<String>::deserialize(delta)?;
        Ok(raw
            .as_deref()
            .and_then(parse_iso8601_utc)
            .unwrap_or(UNIX_EPOCH))
    }
}

fn epoch() -> SystemTime {
    UNIX_EPOCH
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodecEntry {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub failure_class: Option<String>,
    #[serde(with = "iso_time", default = "epoch")]
    pub last_attempt_utc: SystemTime,
    #[serde(rename = "package_family_name", default)]
    pub package: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodecState {
    #[serde(default)]
    pub codecs: BTreeMap<String, CodecEntry>,
}

pub fn load_state(path: &Path) -> CodecState {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_state(path: &Path, state: &CodecState) {
    let Ok(json) = serde_json::to_vec(state) else {
        return;
    };
    let mut temporary_directory = path.as_os_str().to_owned();
    temporary_directory.push(".new");
    let temporary_directory = PathBuf::from(temporary_directory);
    if fs::write(&temporary_directory, json).is_ok()
        && fs::rename(&temporary_directory, path).is_err()
    {
        let _ = fs::remove_file(&temporary_directory);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecOutcome {
    pub codec: Codec,
    pub installed: bool,
    pub detail: &'static str,
}

pub trait CodecEnv {
    fn media_foundation_probe(&self, codec: &str) -> bool;
    fn appx_probe(&self, package: &str) -> impl Future<Output = bool> + Send;
    fn winget_install(&self, store_id: &str) -> impl Future<Output = WingetResult> + Send;
    fn now(&self) -> SystemTime;
}

pub struct Installer<Environment> {
    env: Environment,
}

impl<Environment: CodecEnv> Installer<Environment> {
    pub fn new(env: Environment) -> Installer<Environment> {
        Installer { env }
    }

    pub async fn run(
        &self,
        codecs: &[Codec],
        state: &mut CodecState,
        mut report: impl FnMut(&CodecOutcome),
    ) -> bool {
        let mut dirty = false;
        for codec in codecs {
            let Some(key) = codec.store_ids.first() else {
                continue;
            };
            if self.should_skip(state, key) {
                continue;
            }
            let outcome = self.resolve_one(*codec).await;
            state.codecs.insert(
                (*key).to_owned(),
                CodecEntry {
                    status: if outcome.installed {
                        STATUS_INSTALLED
                    } else {
                        STATUS_FAILED
                    }
                    .to_owned(),
                    failure_class: (!outcome.installed).then(|| outcome.detail.to_owned()),
                    last_attempt_utc: self.env.now(),
                    package: codec.package.to_owned(),
                },
            );
            dirty = true;
            report(&outcome);
        }
        dirty
    }

    async fn resolve_one(&self, codec: Codec) -> CodecOutcome {
        let done = |installed: bool, detail: &'static str| CodecOutcome {
            codec,
            installed,
            detail,
        };
        if self.env.media_foundation_probe(codec.probe) {
            return done(true, "mf");
        }
        if self.env.appx_probe(codec.package).await {
            return done(true, "appx");
        }
        let mut last = FAIL_UNKNOWN;
        for id in codec.store_ids {
            let result = self.env.winget_install(id).await;
            if result.launched && !result.timed_out && result.exit_code == 0 {
                if self.env.media_foundation_probe(codec.probe) {
                    return done(true, "winget+mf");
                }
                if self.env.appx_probe(codec.package).await {
                    return done(true, "winget+appx");
                }
                last = FAIL_UNVERIFIED_INSTALL;
                continue;
            }
            last = classify_winget_failure(&result);
            if last == FAIL_WINGET_MISSING {
                break;
            }
        }
        done(false, last)
    }

    pub fn should_skip(&self, state: &CodecState, key: &str) -> bool {
        let Some(entry) = state.codecs.get(key) else {
            return false;
        };
        match entry.status.as_str() {
            STATUS_INSTALLED => true,
            STATUS_FAILED => {
                let window = if is_transient(entry.failure_class.as_deref().unwrap_or(FAIL_UNKNOWN))
                {
                    TRANSIENT_RETRY_WINDOW
                } else {
                    PERMANENT_RETRY_WINDOW
                };
                self.env
                    .now()
                    .duration_since(entry.last_attempt_utc)
                    .map_or(true, |elapsed| elapsed < window)
            }
            _ => false,
        }
    }
}

pub fn windows_powershell() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("powershell.exe"))
}

fn hidden(program: impl AsRef<OsStr>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

async fn read_all(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> String {
    let mut buffer = Vec::new();
    if let Some(mut async_read) = pipe {
        let cap = u64::try_from(WINGET_OUTPUT_CAP).unwrap_or(u64::MAX);
        let _ = (&mut async_read).take(cap).read_to_end(&mut buffer).await;
        let _ = tokio::io::copy(&mut async_read, &mut tokio::io::sink()).await;
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

fn truncate_bytes(mut text: String, cap: usize) -> String {
    if text.len() > cap {
        let mut at = cap;
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        text.truncate(at);
    }
    text
}

pub struct SystemEnv {
    pub log: Log,
}

impl CodecEnv for SystemEnv {
    fn media_foundation_probe(&self, codec: &str) -> bool {
        probe_decoder(codec) == Some(true)
    }

    async fn appx_probe(&self, package: &str) -> bool {
        let mut command = hidden(windows_powershell());
        command.args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &format!("Get-AppxPackage -Name '{package}' | Select-Object -ExpandProperty Name"),
        ]);
        let Ok(mut child) = command.spawn() else {
            return false;
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let run = async {
            let (standard_output, _) = tokio::join!(read_all(stdout), read_all(stderr));
            let _ = child.wait().await;
            standard_output
        };
        match tokio::time::timeout(APPX_TIMEOUT, run).await {
            Ok(standard_output) => !standard_output.trim().is_empty(),
            Err(_) => false,
        }
    }

    async fn winget_install(&self, store_id: &str) -> WingetResult {
        let mut command = hidden("winget");
        command.args([
            "install",
            "--id",
            store_id,
            "--source",
            "msstore",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--silent",
        ]);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return WingetResult::not_launched();
            }
            Err(error) => return WingetResult::exited(-1, &format!("{:?}", error.kind())),
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let run = async {
            let (standard_output, err) = tokio::join!(read_all(stdout), read_all(stderr));
            let status = child.wait().await;
            (standard_output, err, status)
        };
        let Ok((standard_output, err, status)) = tokio::time::timeout(PER_CODEC_TIMEOUT, run).await
        else {
            return WingetResult::timed_out();
        };
        let code = status
            .ok()
            .and_then(|exit_status| exit_status.code())
            .unwrap_or(-1);
        let half_cap = WINGET_OUTPUT_CAP / 2;
        let output = format!(
            "{}\n{}",
            truncate_bytes(standard_output, half_cap),
            truncate_bytes(err, half_cap)
        );
        self.log.line(&format!(
            "[codec] winget {store_id} exit={code} out={}",
            sanitize_for_console(&output, 400)
        ));
        WingetResult::exited(code, &output)
    }

    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

pub fn report_message(outcome: &CodecOutcome) -> (bool, String) {
    if outcome.installed {
        (
            true,
            format!("{} ready ({}).", outcome.codec.name, outcome.detail),
        )
    } else {
        let when = if is_transient(outcome.detail) {
            "tomorrow"
        } else {
            "next week"
        };
        (
            false,
            format!(
                "{} install failed ({}); will retry {when}.",
                outcome.codec.name, outcome.detail
            ),
        )
    }
}

pub async fn run_check<Environment: CodecEnv>(
    installer: &Installer<Environment>,
    state_path: &Path,
    capabilities: &CodecCapabilities,
    console: &Console,
) {
    let mut state = load_state(state_path);
    let dirty = installer
        .run(&REQUIRED, &mut state, |outcome| {
            let (ok, text) = report_message(outcome);
            let name = match outcome.codec.probe {
                "av1" => "AV1",
                "h265" => "HEVC",
                "vp9" => "VP9",
                _ => outcome.codec.name,
            };
            if ok {
                console.log_success(Component::Codec, &text);
                console.notice(vrcr_shared::console::Color::Gray, &format!("{name} video support is ready."));
                capabilities.refresh();
            } else {
                console.log_warn(Component::Codec, &text);
                let when = if is_transient(outcome.detail) { "tomorrow" } else { "next week" };
                console.notice(vrcr_shared::console::Color::Yellow, &format!("{name} video support couldn't be installed. VRCResolver will try again {when}."));
            }
        })
        .await;
    if dirty {
        save_state(state_path, &state);
    }
}

pub fn start_background_check(
    state_dir: &Path,
    capabilities: Arc<CodecCapabilities>,
    console: Console,
    log: Log,
) -> tokio::task::JoinHandle<()> {
    let _ = fs::create_dir_all(state_dir);
    let path = state_dir.join(STATE_FILE);
    tokio::spawn(async move {
        let installer = Installer::new(SystemEnv { log });
        run_check(&installer, &path, &capabilities, &console).await;
    })
}

#[cfg(test)]
mod tests {
    use super::{WINGET_OUTPUT_CAP, read_all};

    #[tokio::test]
    async fn process_output_is_bounded_and_excess_bytes_are_drained() {
        let bytes = vec![b'x'; WINGET_OUTPUT_CAP * 2];
        let mut reader = bytes.as_slice();
        let output = read_all(Some(&mut reader)).await;
        assert_eq!(output.len(), WINGET_OUTPUT_CAP);
        assert_eq!(reader.len(), 0);
    }
}
