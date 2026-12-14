use vrcr_shared::logutil::sanitize_for_console;

use super::*;

const OG_STDERR_SNIPPET_CHARS: usize = 300;

fn select_og(config: &ShimConfig) -> Option<PathBuf> {
    let known_hashes = config.state_root.join("wrapper_hashes.txt");
    fallback_binary::select(
        &config.executable_directory,
        config.vrc_tools_dir.as_deref(),
        |path| path.is_file(),
        |path| wrapper_identity::classify(path, Some(&known_hashes)) == WrapperKind::Ours,
    )
}

pub fn exec_og_without_runtime(config: &ShimConfig, arguments: &[String]) -> i32 {
    let Some(og_path) = select_og(config) else {
        return 1;
    };
    let working_dir = og_path
        .parent()
        .map_or_else(|| config.executable_directory.clone(), PathBuf::from);
    let mut command = std::process::Command::new(&og_path);
    command
        .args(arguments)
        .current_dir(working_dir)
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, og::CREATE_NO_WINDOW);
    command.status().map_or(1, |exit| exit.code().unwrap_or(1))
}

impl Shim {
    pub(super) async fn fall_back(
        &mut self,
        arguments: &[String],
        url: &str,
        player: Player,
        format_argument: Option<&str>,
        reason: &'static str,
        public_message: Option<String>,
    ) -> (i32, &'static str) {
        if reason == og_reason::ADULT_CONTENT_DISABLED {
            let notice = public_message
                .as_deref()
                .filter(|text| !text.trim().is_empty())
                .unwrap_or(vrcr_shared::console::ADULT_CONTENT_DISABLED_SENTENCE);
            let _ = writeln!(self.stderr, "ERROR: {notice}");
            let _ = self.stderr.flush();
            self.log(&format!(
                "BLOCKED adult content disabled host={}",
                bare_host(url)
            ));
            return (1, "adult-content-disabled");
        }
        if self.server_fallback_reason.is_none() {
            self.server_fallback_reason = Some(reason.to_owned());
        }
        if !matches!(
            reason,
            og_reason::AVPRO_INCOMPATIBLE | og_reason::RESOLVED_URL_REJECTED
        ) {
            let elapsed = self.elapsed_ms();
            self.notify_og_fallback(Some(url), reason, elapsed, public_message)
                .await;
        }
        if source_url::is_direct_media(url) && url_guard::is_safe_to_emit(Some(url)) {
            self.write_url(url);
            self.log(&format!(
                "FALLBACK direct media: emitted source URL host={} reason={reason}",
                bare_host(url)
            ));
            return (0, "direct-media-fallback");
        }
        let re_ask = ReAsk {
            url,
            player,
            format_argument,
        };
        let allowed = re_ask_allowed(reason);
        if !allowed {
            self.log(&format!("FALLBACK og result is final reason={reason}"));
        }
        let outcome = if reason == og_reason::SERVER_FALLBACK_NATIVE {
            "server-fallback-og"
        } else {
            "pipe-failed-og-fallback"
        };
        (
            self.exec_fallback(arguments, Some(url), allowed.then_some(&re_ask), true)
                .await,
            outcome,
        )
    }

    pub async fn notify_og_fallback(
        &mut self,
        url: Option<&str>,
        reason: &str,
        elapsed_ms: i64,
        public_message: Option<String>,
    ) {
        let frame = self.fallback_notice(url, reason, elapsed_ms, public_message);
        self.send_notify(&frame).await;
    }

    pub(super) fn fallback_notice(
        &self,
        url: Option<&str>,
        reason: &str,
        elapsed_ms: i64,
        public_message: Option<String>,
    ) -> WrapperEventNotify {
        WrapperEventNotify {
            action: action::OG_FALLBACK_NOTIFY.to_owned(),
            url: url.map(str::to_owned),
            reason: Some(reason.to_owned()),
            elapsed_ms,
            rid: Some(self.log.rid().to_owned()),
            public_message,
            ..WrapperEventNotify::default()
        }
    }

    pub async fn notify_og_failed(
        &mut self,
        url: &str,
        reason: &str,
        exit_code: i32,
        elapsed_ms: i64,
    ) {
        let frame = WrapperEventNotify {
            action: action::WRAPPER_OG_FAILED.to_owned(),
            url: Some(url.to_owned()),
            reason: Some(reason.to_owned()),
            elapsed_ms,
            rid: Some(self.log.rid().to_owned()),
            exit_code,
            ..WrapperEventNotify::default()
        };
        self.send_notify(&frame).await;
    }

    pub(super) async fn re_ask(&mut self, context: &ReAsk<'_>, og_failure: &str) -> Option<String> {
        if og_failure == "content_not_found" {
            self.log("re-ask skipped: content gone upstream");
            return None;
        }
        if budget::re_ask_is_redundant(
            self.server_fallback_reason.as_deref(),
            self.server_retry_at_ms,
        ) {
            let reason = self.server_fallback_reason.clone().unwrap_or_default();
            self.log(&format!(
                "re-ask skipped: server already re-raced reason={reason}"
            ));
            return None;
        }
        let elapsed = self.elapsed_ms();
        let Some(delay) = budget::re_ask_delay_ms(elapsed, self.server_retry_at_ms) else {
            let at = self
                .server_retry_at_ms
                .map_or_else(|| "-".to_owned(), |number| number.to_string());
            self.log(&format!(
                "re-ask skipped: elapsed_ms={elapsed} retry_at_elapsed_ms={at}"
            ));
            return None;
        };
        if delay > 0 {
            self.log(&format!("re-ask waiting delay_ms={delay} per server hint"));
            tokio::time::sleep(Duration::from_millis(u64::try_from(delay).unwrap_or(0))).await;
        }
        let remaining = budget::TOTAL_MS - self.elapsed_ms();
        self.log(&format!("re-ask start remaining_budget_ms={remaining}"));
        let window =
            Duration::from_millis(u64::try_from((remaining - 250).max(2000)).unwrap_or(2000));
        let retry = self
            .resolve_over_pipe(
                context.url,
                context.player,
                context.format_argument,
                Some(window),
                true,
            )
            .await;
        let Some(url) = retry.url.filter(|url| !url.is_empty()) else {
            self.log(&format!(
                "re-ask did not resolve reason={}",
                retry.fallback_reason.unwrap_or("?")
            ));
            return None;
        };
        Some(self.wrap_for_gateway(&url, false))
    }

    pub(super) fn terminal_failure(
        &mut self,
        arguments: &[String],
        url: Option<&str>,
        bundled_reason: &str,
        timed: bool,
    ) {
        let player = profile::infer_player(profile::dash_f_value(arguments));
        let line = relay::terminal_failure_line(
            self.last_request_id.as_deref().unwrap_or(self.log.rid()),
            &url.filter(|url| !url.is_empty())
                .map_or_else(|| "?".to_owned(), bare_host),
            player.as_str(),
            self.server_fallback_reason.as_deref().unwrap_or("?"),
            bundled_reason,
            if timed { self.elapsed_ms() } else { 0 },
        );
        self.log(&line);
    }

    pub(super) async fn re_ask_or_fail(
        &mut self,
        arguments: &[String],
        url: Option<&str>,
        re_ask: Option<&ReAsk<'_>>,
        timed: bool,
        reason: &str,
    ) -> i32 {
        if let Some(context) = re_ask
            && let Some(retry) = self.re_ask(context, reason).await
        {
            self.log(&format!(
                "re-ask resolved without og host={}",
                bare_host(&retry)
            ));
            self.write_url(&retry);
            return 0;
        }
        self.terminal_failure(arguments, url, reason, timed);
        1
    }

    pub(super) async fn exec_fallback(
        &mut self,
        arguments: &[String],
        url: Option<&str>,
        re_ask: Option<&ReAsk<'_>>,
        timed: bool,
    ) -> i32 {
        let Some(og_path) = select_og(&self.config) else {
            self.log("FALLBACK no-og: no usable vanilla yt-dlp found");
            return self
                .re_ask_or_fail(arguments, url, re_ask, timed, "no_og_binary")
                .await;
        };
        self.log(&format!(
            "FALLBACK og: spawning {} with {} args",
            og_path.display(),
            arguments.len()
        ));
        let elapsed = if timed {
            self.clock.elapsed()
        } else {
            Duration::ZERO
        };
        let og_budget = budget::og_window(elapsed, re_ask.is_some(), self.server_retry_at_ms);
        let working_dir = og_path
            .parent()
            .map_or_else(|| self.config.executable_directory.clone(), PathBuf::from);
        let started = Instant::now();
        let run = match og::run(&og_path, arguments, &working_dir, og_budget).await {
            Ok(og_run) => og_run,
            Err(error) => {
                self.log(&format!(
                    "FALLBACK og: exec failed: {:?}: {error} elapsed_ms={}",
                    error.kind(),
                    ms(started.elapsed())
                ));
                return self
                    .re_ask_or_fail(arguments, url, re_ask, timed, "og_exec_failed")
                    .await;
            }
        };
        let og_ms = ms(started.elapsed());
        self.log(&format!(
            "FALLBACK og: exit={} timed_out={} budget_ms={} elapsed_ms={og_ms} stdout_bytes={} stderr_bytes={}",
            run.exit,
            run.timed_out,
            og_budget.as_millis(),
            run.stdout.len(),
            run.stderr.len()
        ));
        let stderr_text = String::from_utf8_lossy(&run.stderr).into_owned();
        let failure = if run.timed_out {
            "timeout"
        } else {
            og::classify_failure(&stderr_text)
        };
        if run.exit != 0 && !stderr_text.trim().is_empty() {
            self.log(&format!(
                "FALLBACK og stderr: {}",
                sanitize_for_console(stderr_text.trim(), OG_STDERR_SNIPPET_CHARS)
            ));
        }
        if run.exit != 0
            && let Some(url) = url.filter(|url| !url.is_empty())
        {
            self.notify_og_failed(url, failure, run.exit, og_ms).await;
            if let Some(context) = re_ask
                && let Some(retry) = self.re_ask(context, failure).await
            {
                self.log(&format!(
                    "re-ask resolved after og failure host={} suppressed_og_stderr_bytes={}",
                    bare_host(&retry),
                    run.stderr.len()
                ));
                self.write_url(&retry);
                return 0;
            }
        }
        if !run.stdout.is_empty() {
            let _ = self.stdout.write_all(&run.stdout);
            let _ = self.stdout.flush();
        }
        if !run.stderr.is_empty() {
            let _ = self.stderr.write_all(&run.stderr);
            let _ = self.stderr.flush();
        }
        if run.exit != 0 {
            self.terminal_failure(arguments, url, failure, timed);
        }
        run.exit
    }
}

pub(super) fn rejected_reason(url: &str, player: Player) -> Option<&'static str> {
    if player == Player::AvPro && !url_guard::is_avpro_compatible_url(url) {
        Some(og_reason::AVPRO_INCOMPATIBLE)
    } else if !url_guard::is_safe_to_emit(Some(url)) {
        Some(og_reason::RESOLVED_URL_REJECTED)
    } else {
        None
    }
}
