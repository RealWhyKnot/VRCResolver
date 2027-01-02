use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime};

use vrcr_shared::crash::Crash;
use vrcr_shared::log::Log;
use vrcr_shared::paths::AppPaths;
use vrcr_shared::stop::{self, SystemOperations};
use vrcr_shared::{legacy, windows, wire, wrapper_identity};
use vrcr_updater::flow::{self, Host, HttpText};
use vrcr_updater::{
    ASSUME_YES_SUFFIX, DOWNLOAD_CAP, FETCH_TIMEOUT, PROMPT_TIMEOUT, PromptPolicy, USER_AGENT,
    WATCHDOG_PROCESSES, archive, mutex_result_is_free, pids_for_install, prompt_policy, release,
    temporary, wait_for_release,
};

const VERSION: &str = match option_env!("VRCR_VERSION") {
    Some(value) => value,
    None => env!("CARGO_PKG_VERSION"),
};
#[cfg(windows)]
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
const KEY_Y: u16 = 0x59;

struct RealHost {
    log: Log,
    paths: AppPaths,
    helper: PathBuf,
    install_dir: PathBuf,
}

fn tls() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build()
}

fn agent(global: std::time::Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(tls())
        .timeout_global(Some(global))
        .timeout_connect(Some(FETCH_TIMEOUT))
        .timeout_recv_response(Some(FETCH_TIMEOUT))
        .max_redirects(5)
        .http_status_as_error(false)
        .user_agent(USER_AGENT)
        .build()
        .into()
}

fn drive_of(path: &Path) -> String {
    #[cfg(windows)]
    {
        path.components().next().map_or_else(
            || "C:\\".to_owned(),
            |component| format!("{}\\", component.as_os_str().to_string_lossy()),
        )
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        "/".to_owned()
    }
}

fn mutex_free(name: &str) -> bool {
    let outcome =
        windows::NamedMutex::create(name).map(|mut named_mutex| named_mutex.try_acquire());
    mutex_result_is_free(outcome.as_ref().copied())
}

impl RealHost {
    fn print(&self, line: &str, to_err: bool) {
        let result = if to_err {
            writeln!(io::stderr(), "{line}")
        } else {
            writeln!(io::stdout(), "{line}")
        };
        drop(result);
        self.log.line(line);
    }
}

impl Host for RealHost {
    fn say(&self, line: &str) {
        self.print(line, false);
    }

    fn err(&self, line: &str) {
        self.print(line, true);
    }

    fn log(&self, line: &str) {
        self.log.line(line);
    }

    fn file_version(&self, path: &Path) -> Option<String> {
        #[cfg(windows)]
        {
            wrapper_identity::version::query(path)?.file_version
        }
        #[cfg(not(windows))]
        {
            let _ = wrapper_identity::version::query(path);
            let version_file = path.parent()?.join("data").join("version.txt");
            let text = std::fs::read_to_string(version_file).ok()?;
            let trimmed = text.trim();
            let numeric = trimmed.split('-').next().unwrap_or(trimmed).trim();
            (!numeric.is_empty()).then(|| numeric.to_owned())
        }
    }

    fn include_prereleases(&self) -> bool {
        let text = std::fs::read_to_string(self.paths.state_root().join("settings.json")).ok();
        release::include_prereleases(text.as_deref())
    }

    fn get_text(&self, url: &str) -> Result<HttpText, String> {
        let response = agent(FETCH_TIMEOUT)
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .call()
            .map_err(|error| format!("request release metadata: {error}"))?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|header| header.to_str().ok())
            .map(str::to_owned);
        let body = response
            .into_body()
            .read_to_string()
            .map_err(|error| format!("read release metadata: {error}"))?;
        Ok(HttpText {
            status,
            content_type,
            body,
        })
    }

    fn download(&self, url: &str, destination: &Path) -> Result<(), String> {
        self.say("Downloading\u{2026}");
        self.log(&format!(
            "[updater] download GET {url} dest={}",
            destination.display()
        ));
        let response = agent(DOWNLOAD_CAP)
            .get(url)
            .call()
            .map_err(|error| format!("download release asset: {error}"))?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(format!("download returned HTTP {status}"));
        }
        let total = response
            .headers()
            .get("content-length")
            .and_then(|header| header.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        if let Some(total) = total {
            let temporary_directory = std::env::temp_dir();
            archive::check_free_space(
                total,
                windows::free_disk_bytes(&temporary_directory),
                &drive_of(&temporary_directory),
            )?;
            self.log(&format!("[updater] download size={} KiB", total / 1024));
        }
        let mut reader = response
            .into_body()
            .into_with_config()
            .limit(u64::MAX)
            .reader();
        let mut file = File::create(destination)
            .map_err(|error| format!("could not create {}: {error}", destination.display()))?;
        let bytes = io::copy(&mut reader, &mut file)
            .map_err(|error| format!("download failed: {error}"))?;
        file.flush()
            .map_err(|error| format!("flush downloaded asset: {error}"))?;
        self.log(&format!("[updater] download complete bytes={bytes}"));
        Ok(())
    }

    fn extract(&self, zip: &Path, destination: &Path) -> Result<(), String> {
        archive::extract_zip(zip, destination)
    }

    fn prompt(&self) -> bool {
        let assume = legacy::env_with_fallback(ASSUME_YES_SUFFIX);
        match prompt_policy(assume.as_deref(), !io::stdin().is_terminal()) {
            PromptPolicy::Requested => {
                self.say("Update requested from vrcresolver; installing without a second prompt.");
                true
            }
            PromptPolicy::Redirected => {
                self.say(
                    "Update available \u{2014} stdin is redirected, declining update silently.",
                );
                false
            }
            PromptPolicy::Ask => {
                let mut output = io::stdout();
                drop(write!(
                    output,
                    "Update available \u{2014} install now? [Y/N] (auto-N in {}s): ",
                    PROMPT_TIMEOUT.as_secs()
                ));
                drop(output.flush());
                let Some(keys) = windows::KeyReader::open() else {
                    drop(writeln!(output));
                    return false;
                };
                let deadline = Instant::now() + PROMPT_TIMEOUT;
                while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                    match keys.read(left.min(std::time::Duration::from_millis(100))) {
                        Ok(Some(key)) => {
                            let echo = char::from_u32(u32::from(key.character))
                                .filter(|character| !character.is_control());
                            drop(writeln!(
                                output,
                                "{}",
                                echo.map(String::from).unwrap_or_default()
                            ));
                            return key.vk == KEY_Y || matches!(echo, Some('y' | 'Y'));
                        }
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
                drop(writeln!(output));
                false
            }
        }
    }

    fn stop_watchdog(&self) {
        windows::ignore_ctrl_c(true);
        let own = std::process::id();
        let matching_pids = || {
            let named = stop::pids_named(&windows::list_processes(), &WATCHDOG_PROCESSES, own);
            pids_for_install(&named, &self.install_dir, &windows::process_image_path)
        };
        let found = matching_pids();
        if found.is_empty() {
            return;
        }
        let operations = SystemOperations::new(self.helper.clone());
        for pid in &found {
            if !stop::stop(&operations, *pid) {
                self.log(&format!("[updater] watchdog pid={pid} did not exit"));
            }
        }
        let any_left = || !matching_pids().is_empty();
        let free = || mutex_free(wire::WATCHDOG_MUTEX) && mutex_free(legacy::WATCHDOG_MUTEX);
        if let Err(waited) = wait_for_release(&any_left, &free, &std::thread::sleep, &Instant::now)
        {
            self.log(&format!(
                "[updater] watchdog-release wait timed out after {} ms -- proceeding anyway",
                waited.as_millis()
            ));
        }
    }

    fn launch_watchdog(&self, executable: &Path, dir: &Path) -> Result<(), String> {
        windows::ignore_ctrl_c(false);
        let mut command = Command::new(executable);
        command
            .current_dir(dir)
            .env_remove(format!("VRCRESOLVER_{ASSUME_YES_SUFFIX}"))
            .env_remove(format!("WKVRCPROXY_{ASSUME_YES_SUFFIX}"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NEW_CONSOLE);
        }
        command
            .spawn()
            .map(drop)
            .map_err(|error| format!("could not relaunch {}: {error}", executable.display()))
    }

    fn temporary_directory(&self) -> PathBuf {
        std::env::temp_dir()
    }
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = stop::helper_main(&arguments) {
        std::process::exit(code);
    }
    let paths = AppPaths::from_env();
    paths.migrate_from_legacy_product(&mut |line| {
        let _ = writeln!(std::io::stdout(), "{line}");
    });
    let log = Log::install(&paths.logs_dir(), "updater");
    let _crash = Crash::install(paths.crashes_dir(), "updater", VERSION);
    let swept = temporary::sweep(&std::env::temp_dir(), SystemTime::now());
    if swept > 0 {
        log.line(&format!("[updater] swept {swept} stale temp artifacts"));
    }
    let executable =
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from(vrcr_updater::UPDATER_EXECUTABLE));
    let install_dir = executable
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let host = RealHost {
        log,
        paths,
        helper: executable,
        install_dir: install_dir.clone(),
    };
    std::process::exit(flow::run(&host, &install_dir));
}
