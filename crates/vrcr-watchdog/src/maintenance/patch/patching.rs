use super::*;

impl PatchManager {
    pub(super) fn emit(&self, state: &mut TickState, outcome: TickOutcome, message: &str) {
        if state.last_outcome == outcome {
            return;
        }
        state.last_outcome = outcome;
        self.console
            .log_write(Component::Patch, strip_prefix(message));
    }

    pub(super) fn emit_file_only(
        &self,
        state: &mut TickState,
        outcome: TickOutcome,
        message: &str,
    ) {
        if state.last_outcome == outcome {
            return;
        }
        state.last_outcome = outcome;
        self.log.line(message);
    }

    pub(super) fn observe(
        &self,
        state: &mut TickState,
        target: &Path,
        exists: bool,
    ) -> (bool, Option<Stamp>) {
        let stamp = if exists { stamp_of(target) } else { None };
        let settled = stamp.is_some() && stamp == state.previous;
        state.previous = stamp;
        (settled, stamp)
    }

    pub(super) fn ready_to_capture(
        &self,
        state: &mut TickState,
        target: &Path,
        settled: bool,
        stamp: Option<Stamp>,
    ) -> bool {
        if !settled {
            return false;
        }
        if wrapper_identity::looks_complete(target) {
            return true;
        }
        if state.incomplete_reported != stamp {
            state.incomplete_reported = stamp;
            self.console.log_write(
                Component::Patch,
                &format!(
                    "{TARGET_NAME} does not look like a complete download yet; leaving it alone until it does"
                ),
            );
        }
        false
    }

    pub(super) fn report_lock_failure(
        &self,
        state: &mut TickState,
        stage: &str,
        error: &io::Error,
    ) {
        state.lock_failures += 1;
        let detail = format!(
            "{}: {}",
            kind_text(error),
            sanitize_for_console(&error.to_string(), 120)
        );
        if state.lock_failures == 3 {
            self.console.log_warn(
                Component::Patch,
                &format!(
                    "{stage} has failed 3 times in a row -- possible antivirus interference or permissions issue. Last error: {detail}"
                ),
            );
        } else if state.lock_failures > 3 && state.lock_failures.is_multiple_of(20) {
            self.console.log_warn(
                Component::Patch,
                &format!(
                    "{stage} still failing after {} ticks ({detail})",
                    state.lock_failures
                ),
            );
        }
    }

    pub(super) fn tick_core(&self, state: &mut TickState, repair_now: bool) {
        let Some(dir) = self.tools_dir.as_deref() else {
            return;
        };
        let target = dir.join(TARGET_NAME);
        let backup = dir.join(OG_NAME);
        let mut target_exists = target.is_file();
        let backup_exists = backup.is_file();
        let (settled, stamp) = self.observe(state, &target, target_exists);
        let settled =
            settled || (repair_now && stamp.is_some_and(|stamp| stamp_of(&target) == Some(stamp)));

        if !backup_exists {
            if !target_exists {
                self.emit(
                    state,
                    TickOutcome::Waiting,
                    "[patch] tick: VRChat has not installed yt-dlp yet -- waiting",
                );
                return;
            }
            match self.classify(state, &target) {
                WrapperKind::VrcBundledYtDlp => {
                    if !self.wrapper.is_file() {
                        self.emit(
                            state,
                            TickOutcome::WrapperMissing,
                            "[patch] tick: our yt-dlp wrapper is missing from the install -- leaving VRChat's yt-dlp.exe in place",
                        );
                        return;
                    }
                    if !self.ready_to_capture(state, &target, settled, stamp) {
                        return;
                    }
                    if is_target_in_use(&target) {
                        self.emit(
                            state,
                            TickOutcome::Locked,
                            "[patch] tick: yt-dlp.exe locked (VRChat may be mid-CreateProcess) -- deferring backup creation",
                        );
                        return;
                    }
                    if let Err(error) = tools::move_file(&target, &backup, false) {
                        self.report_lock_failure(state, "backup", &error);
                        return;
                    }
                    self.emit(
                        state,
                        TickOutcome::BackupCreated,
                        "[patch] tick: preserved VRChat's yt-dlp.exe as yt-dlp-og.exe",
                    );
                    target_exists = false;
                }
                WrapperKind::Ours => {
                    if is_target_in_use(&target) {
                        self.emit(
                            state,
                            TickOutcome::Locked,
                            "[patch] tick: yt-dlp.exe locked -- deferring recovery delete",
                        );
                        return;
                    }
                    match fs::remove_file(&target) {
                        Ok(()) => self.emit(
                            state,
                            TickOutcome::BackupLost,
                            "[patch] tick: yt-dlp-og.exe is missing and target is our wrapper -- removed the wrapper so VRChat redownloads its yt-dlp",
                        ),
                        Err(error) => self.report_lock_failure(state, "recovery-delete", &error),
                    }
                    return;
                }
                WrapperKind::Unknown => {
                    self.report_unknown(
                        state,
                        settled,
                        "[patch] tick: Tools/yt-dlp.exe is not classified as ours or VRChat-bundled -- not mutating",
                    );
                    return;
                }
            }
        }

        if !self.wrapper.is_file() {
            if state.last_outcome != TickOutcome::WrapperMissing {
                let restored = restore_ytdlp_in_tools(dir, None, &self.console, &self.log);
                state.last_outcome = TickOutcome::WrapperMissing;
                self.console.log_warn(
                    Component::Patch,
                    &format!(
                        "our yt-dlp wrapper is missing from the install; VRChat uses its own resolver until the file is back (restored={restored})"
                    ),
                );
            }
            return;
        }

        if !target_exists {
            if is_target_in_use(&target) {
                self.emit(
                    state,
                    TickOutcome::Locked,
                    "[patch] tick: yt-dlp.exe locked at initial-stage -- deferring",
                );
                return;
            }
            match atomic_copy(&self.wrapper, &target) {
                Ok(()) => {
                    state.last_patch = Some(Instant::now());
                    state.lock_failures = 0;
                    self.emit(
                        state,
                        TickOutcome::InitialStaged,
                        "[patch] tick: wrapper installed in VRChat's Tools folder",
                    );
                }
                Err(error) => self.report_lock_failure(state, "initial-stage", &error),
            }
            return;
        }

        let kind = self.classify(state, &target);
        if kind == WrapperKind::Ours {
            state.lock_failures = 0;
            self.emit_file_only(
                state,
                TickOutcome::Match,
                "[patch] tick: target is our wrapper, no action",
            );
            return;
        }

        if !repair_now
            && state
                .last_patch
                .is_some_and(|instant| instant.elapsed() < MIN_REAPPLY_GAP)
        {
            return;
        }

        if kind == WrapperKind::VrcBundledYtDlp {
            if !self.ready_to_capture(state, &target, settled, stamp) {
                return;
            }
            if is_target_in_use(&target) {
                self.emit(
                    state,
                    TickOutcome::Locked,
                    "[patch] tick: yt-dlp.exe locked (VRChat or yt-dlp running) -- deferring re-apply",
                );
                return;
            }
            match atomic_copy(&target, &backup).and_then(|()| atomic_copy(&self.wrapper, &target)) {
                Ok(()) => {
                    state.last_patch = Some(Instant::now());
                    state.lock_failures = 0;
                    self.emit(
                        state,
                        TickOutcome::Reapplied,
                        "[patch] yt-dlp.exe was updated by VRChat -- refreshed yt-dlp-og.exe, wrapper re-applied.",
                    );
                }
                Err(error) => {
                    self.report_lock_failure(state, "re-apply", &error);
                    self.emit(
                        state,
                        TickOutcome::ReapplyFailed,
                        "[patch] tick: re-apply failed (sharing violation) -- retry next tick",
                    );
                }
            }
            return;
        }

        self.report_unknown(
            state,
            settled,
            "[patch] tick: target is neither our wrapper nor VRChat-bundled -- not mutating",
        );
    }

    fn report_unknown(&self, state: &mut TickState, settled: bool, message: &str) {
        if settled {
            self.emit(state, TickOutcome::UnknownTarget, message);
        } else {
            self.emit_file_only(
                state,
                TickOutcome::Settling,
                "[patch] tick: yt-dlp.exe is still being written -- waiting for it to settle",
            );
        }
    }
}
