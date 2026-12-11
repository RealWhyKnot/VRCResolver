use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use vrcr_shared::crash::Crash;
use vrcr_shared::hosts;
use vrcr_shared::log::Log;
use vrcr_shared::logutil::UtcStamp;
use vrcr_shared::paths::AppPaths;
use vrcr_shared::stop::{self, SystemOperations};
use vrcr_shared::tools::{self, RealOperations, RestoreOutcome};
use vrcr_shared::windows::{self, Elevated};
#[cfg(windows)]
use vrcr_shared::wininet;
use vrcr_uninstaller::flow::{self, Host};
use vrcr_uninstaller::{SETTLE, WATCHDOG_PROCESSES, state_roots};

const VERSION: &str = match option_env!("VRCR_VERSION") {
    Some(value) => value,
    None => env!("CARGO_PKG_VERSION"),
};
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const CHECK_POLL: Duration = Duration::from_millis(50);

struct RealHost {
    log: Log,
    paths: AppPaths,
    operations: SystemOperations,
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

fn hidden(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
}

impl Host for RealHost {
    fn say(&self, line: &str) {
        self.print(line, false);
    }

    fn err(&self, line: &str) {
        self.print(line, true);
    }

    fn watchdog_pids(&self) -> Vec<u32> {
        stop::pids_named(
            &windows::list_processes(),
            &WATCHDOG_PROCESSES,
            std::process::id(),
        )
    }

    fn image_path(&self, pid: u32) -> Option<PathBuf> {
        windows::process_image_path(pid)
    }

    fn alive(&self, pid: u32) -> bool {
        windows::process_alive(pid)
    }

    fn stop(&self, pid: u32) -> bool {
        stop::stop(&self.operations, pid)
    }

    fn settle(&self) {
        std::thread::sleep(SETTLE);
    }

    fn tools_dir(&self) -> Option<PathBuf> {
        self.paths.vrc_tools_dir(None)
    }

    fn sweep_tools(&self, dir: &Path) {
        tools::sweep(dir, &self.log, &windows::process_alive);
    }

    fn restore_tools(&self, dir: &Path) -> (RestoreOutcome, String) {
        tools::restore(dir, None, &RealOperations)
    }

    fn hosts_has_entry(&self) -> bool {
        std::fs::read(hosts::hosts_path())
            .is_ok_and(|bytes| hosts::contains_bypass_entry(&String::from_utf8_lossy(&bytes)))
    }

    fn elevate(&self, executable: &Path, argument: &str, timeout: Duration) -> Elevated {
        windows::run_elevated(executable, argument, timeout)
    }

    fn run_check(&self, executable: &Path, argument: &str) -> Option<i32> {
        let mut child = hidden(&mut Command::new(executable))
            .arg(argument)
            .spawn()
            .ok()?;
        let deadline = Instant::now() + CHECK_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(CHECK_POLL),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }

    fn restore_wininet(&self) -> Result<(), String> {
        #[cfg(windows)]
        {
            let marker = self.paths.state_root().join(wininet::MARKER_FILE);
            if !marker.is_file() {
                return Ok(());
            }
            let key = windows::HkcuKey::create(wininet::KEY_PATH)
                .map_err(|error| format!("open WinINet registry key: {error}"))?;
            let mut store = windows::RegistryDword {
                key: &key,
                name: wininet::VALUE_NAME,
            };
            wininet::restore(Some(&mut store), &marker, &mut |line| self.say(&line))
                .map_err(|error| format!("restore WinINet settings: {error}"))
        }
        #[cfg(not(windows))]
        {
            Ok(())
        }
    }

    fn close_log(&self) {
        self.log.close();
    }

    fn remove_dir(&self, dir: &Path) -> Result<bool, String> {
        if !dir.is_dir() {
            return Ok(false);
        }
        std::fs::remove_dir_all(dir)
            .map(|()| true)
            .map_err(|error| format!("remove installation directory: {error}"))
    }

    fn remove_file(&self, path: &Path) -> Result<bool, String> {
        if !path.is_file() {
            return Ok(false);
        }
        std::fs::remove_file(path)
            .map(|()| true)
            .map_err(|error| format!("remove installation file: {error}"))
    }

    fn remove_empty_dir(&self, dir: &Path) -> bool {
        std::fs::remove_dir(dir).is_ok()
    }

    fn temporary_directory(&self) -> PathBuf {
        std::env::temp_dir()
    }

    fn utc_stamp(&self) -> UtcStamp {
        UtcStamp::at(SystemTime::now())
    }

    fn spawn_hidden_command(
        &self,
        arguments: &str,
        current_directory: &Path,
    ) -> Result<(), String> {
        let mut command = Command::new("cmd.exe");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.raw_arg(arguments);
        }
        #[cfg(not(windows))]
        command.arg(arguments);
        hidden(&mut command)
            .current_dir(current_directory)
            .spawn()
            .map(drop)
            .map_err(|error| format!("could not start cmd.exe: {error}"))
    }
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = stop::helper_main(&arguments) {
        std::process::exit(code);
    }
    windows::ignore_ctrl_c(true);
    let paths = AppPaths::from_env();
    paths.migrate_from_legacy_product(&mut |line| {
        let _ = writeln!(std::io::stdout(), "{line}");
    });
    let log = Log::install(&paths.logs_dir(), "uninstaller");
    let _crash = Crash::install(paths.crashes_dir(), "uninstaller", VERSION);
    #[cfg(windows)]
    let fallback_name = "vrcresolver.Uninstaller.exe";
    #[cfg(not(windows))]
    let fallback_name = "vrcresolver-uninstaller";
    let executable = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(fallback_name));
    let roots = state_roots(&paths);
    let host = RealHost {
        log,
        paths,
        operations: SystemOperations::new(executable.clone()),
    };
    std::process::exit(flow::run(&host, &executable, &roots));
}
