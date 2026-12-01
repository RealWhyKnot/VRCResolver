use super::*;
use crate::monitoring::vrchat::Session;

pub const VRCHAT_EXIT: &str = "shutdown-vrchat_exit";

impl PatchManager {
    pub fn pause_for_vrchat_exit(&self) -> bool {
        let mut state = self.lock();
        if state.restored || state.paused {
            return false;
        }
        let Some(dir) = self.tools_dir.as_deref() else {
            return false;
        };
        let (outcome, detail) = tools::restore(dir, None, &RealOperations);
        if outcome == RestoreOutcome::Failed {
            self.log.line(&format!(
                "[patch] restore (vrchat-exit): {outcome:?} {detail}"
            ));
            return false;
        }
        tools::sweep(dir, &self.log, &self.alive);
        state.paused = true;
        state.previous = None;
        state.incomplete_reported = None;
        state.last_outcome = TickOutcome::None;
        state.lock_failures = 0;
        let flag = self.write_clean_exit_flag();
        self.log.line(&format!(
            "[patch] restore (vrchat-exit): {outcome:?} {detail} flag={flag}"
        ));
        drop(state);
        true
    }

    pub fn resume_after_vrchat_launch(&self) -> bool {
        let mut state = self.lock();
        if state.restored || !state.paused {
            return false;
        }
        state.paused = false;
        if let Err(error) = fs::remove_file(&self.clean_exit_flag)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            self.console.log_warn(
                Component::Patch,
                &format!("could not remove clean_exit.flag: {error}"),
            );
        }
        self.log
            .line("[patch] VRChat opened again; patching resumes");
        self.tick_core(&mut state, false);
        drop(state);
        true
    }

    pub fn paused_for_vrchat(&self) -> bool {
        self.lock().paused
    }
}

pub struct PatchSession {
    patcher: Arc<PatchManager>,
    state_dir: PathBuf,
    console: Console,
}

impl PatchSession {
    pub fn new(patcher: Arc<PatchManager>, state_dir: &Path, console: Console) -> PatchSession {
        PatchSession {
            patcher,
            state_dir: state_dir.to_path_buf(),
            console,
        }
    }
}

impl Session for PatchSession {
    fn exited(&self) -> bool {
        if !self.patcher.pause_for_vrchat_exit() {
            return false;
        }
        crate::diagnostics::startup::record(&self.state_dir, VRCHAT_EXIT);
        self.console.log_write(
            Component::Patch,
            "VRChat closed; its own yt-dlp is back in place until it opens again.",
        );
        true
    }

    fn gave_up(&self, tries: u32) {
        self.console.log_warn(
            Component::Patch,
            &format!(
                "VRChat closed, but its own yt-dlp.exe could not be put back after {tries} tries; \
                 it will be tried again when VRChat next opens and closes."
            ),
        );
    }

    fn launched(&self) {
        if !self.patcher.resume_after_vrchat_launch() {
            return;
        }
        crate::diagnostics::startup::record(&self.state_dir, "running");
        self.console.log_write(
            Component::Patch,
            "VRChat opened; reconnecting its video player.",
        );
    }
}
