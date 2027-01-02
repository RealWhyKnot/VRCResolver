use std::path::{Path, PathBuf};
use std::time::Duration;

use vrcr_shared::install_manifest::MANIFEST_RELATIVE_PATH;
use vrcr_shared::tools::RestoreOutcome;
use vrcr_shared::windows::Elevated;
use vrcr_shared::{hosts, relay_tls, wire};

use crate::{
    CloseReport, HOSTS_TIMEOUT, TLS_TIMEOUT, WATCHDOG_EXECUTABLE, close_watchdogs, comparable,
    install_files, install_subdirs,
};
#[cfg(not(unix))]
use crate::{rmdir_log_name, self_delete_arguments};

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERRORS: i32 = 2;

pub trait Host {
    fn say(&self, line: &str);
    fn err(&self, line: &str);
    fn watchdog_pids(&self) -> Vec<u32>;
    fn image_path(&self, pid: u32) -> Option<PathBuf>;
    fn alive(&self, pid: u32) -> bool;
    fn stop(&self, pid: u32) -> bool;
    fn settle(&self);
    fn tools_dir(&self) -> Option<PathBuf>;
    fn sweep_tools(&self, dir: &Path);
    fn restore_tools(&self, dir: &Path) -> (RestoreOutcome, String);
    fn hosts_has_entry(&self) -> bool;
    fn elevate(&self, executable: &Path, argument: &str, timeout: Duration) -> Elevated;
    fn run_check(&self, executable: &Path, argument: &str) -> Option<i32>;
    fn restore_wininet(&self) -> Result<(), String>;
    fn close_log(&self);
    fn remove_dir(&self, dir: &Path) -> Result<bool, String>;
    fn remove_file(&self, path: &Path) -> Result<bool, String>;
    fn remove_empty_dir(&self, dir: &Path) -> bool;
    fn temporary_directory(&self) -> PathBuf;
    fn utc_stamp(&self) -> vrcr_shared::logutil::UtcStamp;
    fn spawn_hidden_command(&self, arguments: &str, current_directory: &Path)
    -> Result<(), String>;
}

fn run_step(host: &dyn Host, step: &str, body: impl FnOnce() -> Result<(), String>) -> u32 {
    host.say(&format!("[uninstall] {step} start"));
    match body() {
        Ok(()) => {
            host.say(&format!("[uninstall] {step} ok"));
            0
        }
        Err(text) => {
            host.err(&format!("[uninstall] {step} ERROR {text}"));
            1
        }
    }
}

pub fn close_watchdog(host: &dyn Host, install_dir: &Path) -> Result<CloseReport, String> {
    let pids = host.watchdog_pids();
    let report = close_watchdogs(
        &pids,
        install_dir,
        &|pid| host.image_path(pid),
        &|pid| host.alive(pid),
        &|pid| host.stop(pid),
    );
    host.say(&report.summary());
    if let Some(text) = report.error() {
        return Err(text);
    }
    if report.matched > 0 {
        host.settle();
    }
    Ok(report)
}

pub fn restore_ytdlp(host: &dyn Host, tools: Option<&Path>) -> Result<(), String> {
    let Some(tools) = tools else {
        host.say("[uninstall] restore-yt-dlp skipped: VRChat Tools dir not found");
        return Ok(());
    };
    host.sweep_tools(tools);
    wire::remove_tcp_endpoint(&tools.join(wire::IPC_TCP_FILE));
    let (outcome, detail) = host.restore_tools(tools);
    host.sweep_tools(tools);
    match outcome {
        RestoreOutcome::Failed => {
            host.err(&format!(
                "[uninstall] WARNING: yt-dlp.exe was not restored ({detail}) -- check Tools/yt-dlp.exe by hand; deleting it makes VRChat re-download its own on next launch."
            ));
            Err(format!(
                "Tools/yt-dlp.exe could not be restored -- {detail}"
            ))
        }
        RestoreOutcome::RemovedOrphanWrapper => {
            host.say(
                "[uninstall] yt-dlp-og.exe was missing; removed our Tools/yt-dlp.exe so VRChat redownloads its yt-dlp on next session.",
            );
            Ok(())
        }
        other => {
            host.say(&format!("[uninstall] restore-yt-dlp {other:?}: {detail}"));
            Ok(())
        }
    }
}

fn elevated_exit(
    step: &str,
    result: Elevated,
    timeout: Duration,
    declined: &str,
    host: &dyn Host,
) -> Result<(), String> {
    match result {
        Elevated::Exited(0) => Ok(()),
        Elevated::Exited(code) => Err(format!("elevated {step} exited with code {code}")),
        Elevated::Declined => {
            host.say(declined);
            Ok(())
        }
        Elevated::TimedOut => {
            host.say(&format!(
                "[uninstall] {step} elevation child still running after {}s",
                timeout.as_secs()
            ));
            Ok(())
        }
        Elevated::Failed(text) => Err(format!("could not start the elevated {step}: {text}")),
    }
}

pub fn remove_hosts(host: &dyn Host, watchdog: &Path) -> Result<(), String> {
    if !watchdog.is_file() {
        host.say("[uninstall] remove-hosts skipped: watchdog exe missing (can't re-exec elevated)");
        return Ok(());
    }
    if !host.hosts_has_entry() {
        host.say("[uninstall] remove-hosts skipped: entry already absent");
        return Ok(());
    }
    let result = host.elevate(watchdog, hosts::REMOVE_ARGUMENT, HOSTS_TIMEOUT);
    elevated_exit(
        "remove-hosts",
        result,
        HOSTS_TIMEOUT,
        "UAC declined \u{2014} hosts entry left in place. Remove it manually if desired.",
        host,
    )
}

pub fn remove_relay_tls(host: &dyn Host, watchdog: &Path) -> Result<(), String> {
    if !watchdog.is_file() {
        host.say(
            "[uninstall] remove-relay-tls skipped: watchdog exe missing (can't re-exec elevated)",
        );
        return Ok(());
    }
    if host.run_check(watchdog, relay_tls::CHECK_ARGUMENT) == Some(relay_tls::CHECK_CLEAN) {
        host.say(
            "[uninstall] remove-relay-tls skipped: no relay certificate or legacy binding left",
        );
        return Ok(());
    }
    let result = host.elevate(watchdog, relay_tls::REMOVE_ARGUMENT, TLS_TIMEOUT);
    elevated_exit(
        "remove-relay-tls",
        result,
        TLS_TIMEOUT,
        "UAC declined -- localhost.youtube.com HTTPS certificate/bindings may be left in place.",
        host,
    )
}

pub fn wipe_state(host: &dyn Host, roots: &[PathBuf]) -> Result<(), String> {
    host.close_log();
    let mut wiped = 0;
    let mut failed = 0;
    for root in roots {
        match host.remove_dir(root) {
            Ok(true) => wiped += 1,
            Ok(false) => {}
            Err(text) => {
                failed += 1;
                host.err(&format!(
                    "[uninstall] could not wipe {}: {text}",
                    root.display()
                ));
            }
        }
    }
    host.say(&format!("[uninstall] wipe-state directories_wiped={wiped}"));
    if failed > 0 {
        return Err(format!("{failed} state folder(s) could not be removed"));
    }
    Ok(())
}

pub fn remove_install_files(
    host: &dyn Host,
    install_dir: &Path,
    executable: &Path,
) -> Result<(), String> {
    let manifest = std::fs::read_to_string(install_dir.join(MANIFEST_RELATIVE_PATH)).ok();
    let files = install_files(manifest.as_deref());
    let running = comparable(executable);
    let mut removed = 0;
    let mut failed = 0;
    for relative in &files {
        let path = install_dir.join(relative);
        if comparable(&path) == running {
            continue;
        }
        match host.remove_file(&path) {
            Ok(true) => removed += 1,
            Ok(false) => {}
            Err(text) => {
                failed += 1;
                host.err(&format!(
                    "[uninstall] could not remove {}: {text}",
                    path.display()
                ));
            }
        }
    }
    for dir in install_subdirs(&files) {
        host.remove_empty_dir(&install_dir.join(dir));
    }
    host.say(&format!("[uninstall] remove-files removed={removed}"));
    if failed > 0 {
        return Err(format!("{failed} file(s) could not be removed"));
    }
    Ok(())
}

fn other_files_left(install_dir: &Path, executable: &Path) -> bool {
    let running = comparable(executable);
    std::fs::read_dir(install_dir).is_ok_and(|entries| {
        entries
            .filter_map(Result::ok)
            .any(|entry| comparable(&entry.path()) != running)
    })
}

pub fn schedule_self_delete(
    host: &dyn Host,
    install_dir: &Path,
    executable: &Path,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        let _ = host.remove_file(executable)?;
        let _ = host.remove_empty_dir(install_dir);
        host.say("[uninstall] schedule-self-delete removed executable directly");
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let temporary_directory = host.temporary_directory();
        let log = temporary_directory.join(rmdir_log_name(&host.utc_stamp()));
        let arguments = self_delete_arguments(install_dir, executable, &log)?;
        host.spawn_hidden_command(&arguments, &temporary_directory)?;
        host.say(&format!(
            "[uninstall] schedule-self-delete cmd-log={}",
            log.display()
        ));
        Ok(())
    }
}

pub fn run(host: &dyn Host, executable: &Path, roots: &[PathBuf]) -> i32 {
    let install_dir = executable.parent().unwrap_or_else(|| Path::new("."));
    let watchdog = install_dir.join(WATCHDOG_EXECUTABLE);
    host.say(&format!(
        "[uninstall] start installDir={}",
        install_dir.display()
    ));

    if run_step(host, "close-watchdog", || {
        close_watchdog(host, install_dir).map(drop)
    }) > 0
    {
        host.say("Uninstall stopped at close-watchdog -- see the message above.");
        return EXIT_ERRORS;
    }
    let tools = host.tools_dir();
    let mut errors = 0;
    errors += run_step(host, "restore-yt-dlp", || {
        restore_ytdlp(host, tools.as_deref())
    });
    errors += run_step(host, "remove-hosts", || remove_hosts(host, &watchdog));
    errors += run_step(host, "remove-relay-tls", || {
        remove_relay_tls(host, &watchdog)
    });
    errors += run_step(host, "restore-wininet-limit", || host.restore_wininet());
    errors += run_step(host, "wipe-state", || wipe_state(host, roots));
    errors += run_step(host, "remove-files", || {
        remove_install_files(host, install_dir, executable)
    });
    errors += run_step(host, "schedule-self-delete", || {
        schedule_self_delete(host, install_dir, executable)
    });

    if errors == 0 && other_files_left(install_dir, executable) {
        host.say(&format!(
            "VRCResolver uninstalled. Files it didn't install were left in {}.",
            install_dir.display()
        ));
        EXIT_OK
    } else if errors == 0 {
        host.say("VRCResolver uninstalled. The install folder will disappear in a moment.");
        EXIT_OK
    } else {
        host.say(&format!(
            "Uninstall finished with {errors} non-fatal error(s) \u{2014} see messages above."
        ));
        EXIT_ERRORS
    }
}
