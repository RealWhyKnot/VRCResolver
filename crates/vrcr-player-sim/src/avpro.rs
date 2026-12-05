use crate::report::{AvproOptions, AvproSimulationReport};

#[cfg(not(windows))]
pub fn run(options: &AvproOptions) -> AvproSimulationReport {
    let mut report = AvproSimulationReport::empty(&options.url, options.live);
    report
        .failures
        .push("Windows Media Foundation AVPro simulator requires Windows".to_owned());
    report
}

#[cfg(windows)]
pub fn run(options: &AvproOptions) -> AvproSimulationReport {
    windows_engine::run(options)
}

#[cfg(windows)]
mod windows_engine {
    use std::sync::mpsc::{Receiver, RecvTimeoutError};
    use std::time::{Duration, Instant};

    use windows::Win32::Media::MediaFoundation::{
        IMFMediaEngine, MF_MEDIA_ENGINE_EVENT_CANPLAY, MF_MEDIA_ENGINE_EVENT_ERROR,
        MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, MF_MEDIA_ENGINE_EVENT_SEEKED,
        MF_MEDIA_ENGINE_EVENT_WAITING,
    };
    use windows_core::BSTR;

    use crate::media_foundation::{
        EngineEvent, elapsed_milliseconds, run_on_worker, with_media_engine,
    };
    use crate::report::{AvproOptions, AvproSeekReport, AvproSimulationReport, seek_landed_within};

    const EVENT_ERROR: u32 = MF_MEDIA_ENGINE_EVENT_ERROR.0.cast_unsigned();
    const EVENT_LOADED_METADATA: u32 = MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0.cast_unsigned();
    const EVENT_WAITING: u32 = MF_MEDIA_ENGINE_EVENT_WAITING.0.cast_unsigned();
    const EVENT_CAN_PLAY: u32 = MF_MEDIA_ENGINE_EVENT_CANPLAY.0.cast_unsigned();
    const EVENT_SEEKED: u32 = MF_MEDIA_ENGINE_EVENT_SEEKED.0.cast_unsigned();
    const LOAD_TIMEOUT: Duration = Duration::from_secs(25);
    const SEEK_TIMEOUT: Duration = Duration::from_secs(15);
    const ADVANCE_TIMEOUT: Duration = Duration::from_secs(10);
    const POLL_SLICE: Duration = Duration::from_millis(40);
    const SEEK_TOLERANCE_SECONDS: f64 = 3.0;

    pub(super) fn run(options: &AvproOptions) -> AvproSimulationReport {
        let owned_options = options.clone();
        match run_on_worker(move || run_on_media_thread(&owned_options)) {
            Ok(report) => report,
            Err(error) => {
                let mut report = AvproSimulationReport::empty(&options.url, options.live);
                report.failures.push(error);
                report
            }
        }
    }

    fn run_on_media_thread(options: &AvproOptions) -> AvproSimulationReport {
        let mut report = AvproSimulationReport::empty(&options.url, options.live);
        if let Err(error) = with_media_engine(|engine, receiver| {
            run_session(engine, receiver, options, &mut report);
        }) {
            report.failures.push(error);
        }
        report.passed = report.failures.is_empty();
        report
    }

    fn run_session(
        engine: &IMFMediaEngine,
        receiver: &Receiver<EngineEvent>,
        options: &AvproOptions,
        report: &mut AvproSimulationReport,
    ) {
        // SAFETY: Muting audio prevents headless playback from emitting sound on the host.
        let _ = unsafe { engine.SetMuted(true) };

        if let Err(error) = load_source(engine, receiver, &options.url, report) {
            report.failures.push(error);
            return;
        }

        inspect_metadata(engine, options, report);

        if let Err(error) = start_and_advance(engine, receiver, 0.25, report) {
            report.failures.push(error);
        }

        if options.live {
            if let Err(error) = verify_live_advance(engine, receiver, report) {
                report.failures.push(error);
            }
        } else {
            run_vod_seeks(engine, receiver, report);
            run_reload_check(engine, receiver, &options.url, report);
        }

        if capture_media_error(engine, report)
            && !report.failures.iter().any(|failure| {
                failure.contains("IMFMediaError") || failure.contains("raised ERROR")
            })
        {
            report.failures.push(format!(
                "media engine reported IMFMediaError at end of session (code={:?}, hresult={:?})",
                report.media_error_code, report.extended_error_hresult
            ));
        }
    }

    fn load_source(
        engine: &IMFMediaEngine,
        receiver: &Receiver<EngineEvent>,
        url: &str,
        report: &mut AvproSimulationReport,
    ) -> Result<(), String> {
        drain_events(receiver);
        let source = BSTR::from(url);
        // SAFETY: source is a valid BSTR containing the target playback URL.
        unsafe { engine.SetSource(&source) }
            .map_err(|error| format!("SetSource failed for {url}: {error}"))?;
        // SAFETY: Load triggers asynchronous media pipeline open after SetSource.
        unsafe { engine.Load() }.map_err(|error| format!("Load failed for {url}: {error}"))?;
        wait_for_ready(engine, receiver, report)
    }

    fn wait_for_ready(
        engine: &IMFMediaEngine,
        receiver: &Receiver<EngineEvent>,
        report: &mut AvproSimulationReport,
    ) -> Result<(), String> {
        let started = Instant::now();
        let mut loaded_metadata = false;
        let mut can_play = false;
        while started.elapsed() < LOAD_TIMEOUT {
            pump_video_tick(engine);
            match receiver.recv_timeout(POLL_SLICE) {
                Ok(event) => match event.code {
                    EVENT_LOADED_METADATA => loaded_metadata = true,
                    EVENT_CAN_PLAY => can_play = true,
                    EVENT_ERROR => {
                        capture_media_error(engine, report);
                        return Err(format!(
                            "media engine raised ERROR while loading (param1={}, param2=0x{:x})",
                            event.first_parameter, event.second_parameter
                        ));
                    }
                    _ => {}
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("media engine callback channel closed unexpectedly".to_owned());
                }
            }
            if loaded_metadata && can_play {
                if capture_media_error(engine, report) {
                    return Err(
                        "media engine reported non-null IMFMediaError after CANPLAY".to_owned()
                    );
                }
                return Ok(());
            }
        }
        capture_media_error(engine, report);
        Err(format!(
            "timed out waiting for LOADEDMETADATA+CANPLAY (metadata={loaded_metadata}, can_play={can_play})"
        ))
    }

    fn inspect_metadata(
        engine: &IMFMediaEngine,
        options: &AvproOptions,
        report: &mut AvproSimulationReport,
    ) {
        // SAFETY: Querying video/audio presence and duration on a loaded IMFMediaEngine is safe.
        report.has_video = unsafe { engine.HasVideo() }.as_bool();
        // SAFETY: Querying audio track presence on a loaded IMFMediaEngine is safe.
        report.has_audio = unsafe { engine.HasAudio() }.as_bool();
        // SAFETY: Querying duration on a loaded IMFMediaEngine returns seconds or NaN/infinity.
        let raw_duration = unsafe { engine.GetDuration() };
        report.duration_seconds = if raw_duration.is_finite() && raw_duration > 0.0 {
            raw_duration
        } else {
            0.0
        };

        let mut width = 0u32;
        let mut height = 0u32;
        // SAFETY: width and height are distinct valid stack pointers for GetNativeVideoSize.
        if unsafe { engine.GetNativeVideoSize(Some(&mut width), Some(&mut height)) }.is_ok() {
            report.width = width;
            report.height = height;
        }

        // SAFETY: GetSeekable returns a COM range interface on a loaded media engine.
        if let Ok(seekable) = unsafe { engine.GetSeekable() } {
            // SAFETY: GetLength queries the number of seekable time ranges.
            let count = unsafe { seekable.GetLength() };
            report.seekable_ranges = usize::try_from(count).unwrap_or(0);
        }

        if !report.has_video {
            report
                .failures
                .push("media engine reported has_video == false".to_owned());
        }
        if options.expect_audio && !report.has_audio {
            report
                .failures
                .push("media engine reported has_audio == false".to_owned());
        }
        if report.width == 0 || report.height == 0 {
            report.failures.push(format!(
                "video reported zero dimensions ({}x{})",
                report.width, report.height
            ));
        }
        if let Some(min_height) = options.min_height
            && report.height < min_height
        {
            report.failures.push(format!(
                "video height {} is below minimum {}",
                report.height, min_height
            ));
        }
        if !options.live && report.duration_seconds <= 0.0 {
            report
                .failures
                .push("VOD media engine reported zero or non-finite duration".to_owned());
        }
        if !options.live && report.seekable_ranges == 0 {
            report
                .failures
                .push("VOD media engine reported zero seekable time ranges".to_owned());
        }
    }

    fn start_and_advance(
        engine: &IMFMediaEngine,
        receiver: &Receiver<EngineEvent>,
        minimum_advance: f64,
        report: &mut AvproSimulationReport,
    ) -> Result<(), String> {
        // SAFETY: GetCurrentTime is valid on a loaded media engine.
        report.initial_time_seconds = sanitize_time(unsafe { engine.GetCurrentTime() });
        // SAFETY: Play begins playback on a loaded media engine.
        unsafe { engine.Play() }.map_err(|error| format!("Play failed: {error}"))?;
        let advanced = wait_for_advance(
            engine,
            receiver,
            report.initial_time_seconds,
            minimum_advance,
            ADVANCE_TIMEOUT,
            report,
        )?;
        report.advanced_time_seconds = advanced;
        Ok(())
    }

    fn verify_live_advance(
        engine: &IMFMediaEngine,
        receiver: &Receiver<EngineEvent>,
        report: &mut AvproSimulationReport,
    ) -> Result<(), String> {
        let baseline = report.advanced_time_seconds;
        let advanced = wait_for_advance(engine, receiver, baseline, 0.5, ADVANCE_TIMEOUT, report)?;
        report.advanced_time_seconds = advanced;
        Ok(())
    }

    fn run_vod_seeks(
        engine: &IMFMediaEngine,
        receiver: &Receiver<EngineEvent>,
        report: &mut AvproSimulationReport,
    ) {
        let duration = report.duration_seconds;
        if duration <= 0.0 {
            return;
        }
        let targets = [
            ("late_join_sync", duration * 0.35),
            ("forward_scrub", duration * 0.75),
            ("backward_scrub", duration * 0.25),
            ("restart_zero", 0.0),
        ];
        for (label, target_seconds) in targets {
            let step = perform_seek(engine, receiver, label, target_seconds, report);
            if !step.passed {
                let reason = step.reason.as_deref().unwrap_or("seek check failed");
                report
                    .failures
                    .push(format!("AVPro seek '{label}' failed: {reason}"));
            }
            report.seeks.push(step);
        }
    }

    fn perform_seek(
        engine: &IMFMediaEngine,
        receiver: &Receiver<EngineEvent>,
        label: &str,
        target_seconds: f64,
        report: &mut AvproSimulationReport,
    ) -> AvproSeekReport {
        drain_events(receiver);
        let started = Instant::now();
        // SAFETY: SetCurrentTime requests a seek on a loaded media engine.
        if let Err(error) = unsafe { engine.SetCurrentTime(target_seconds) } {
            return AvproSeekReport {
                label: label.to_owned(),
                target_seconds,
                landed_seconds: None,
                advanced_to_seconds: None,
                latency_milliseconds: elapsed_milliseconds(started.elapsed()),
                waiting_events: 0,
                passed: false,
                reason: Some(format!("SetCurrentTime failed: {error}")),
            };
        }

        let mut waiting_events = 0usize;
        let mut seeked = false;
        let mut failure_reason = None;
        while started.elapsed() < SEEK_TIMEOUT {
            pump_video_tick(engine);
            match receiver.recv_timeout(POLL_SLICE) {
                Ok(event) => match event.code {
                    EVENT_SEEKED => {
                        seeked = true;
                        break;
                    }
                    EVENT_WAITING => waiting_events += 1,
                    EVENT_ERROR => {
                        capture_media_error(engine, report);
                        failure_reason = Some(format!(
                            "media engine raised ERROR during seek (param1={}, param2=0x{:x})",
                            event.first_parameter, event.second_parameter
                        ));
                        break;
                    }
                    _ => {}
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    failure_reason = Some("callback channel disconnected during seek".to_owned());
                    break;
                }
            }
        }
        let latency_milliseconds = elapsed_milliseconds(started.elapsed());
        if !seeked && failure_reason.is_none() {
            failure_reason = Some("timed out waiting for MF_MEDIA_ENGINE_EVENT_SEEKED".to_owned());
        }

        // SAFETY: GetCurrentTime reads the landed playback position after SEEKED.
        let landed = sanitize_time(unsafe { engine.GetCurrentTime() });
        let mut advanced_to_seconds = None;

        if failure_reason.is_none() {
            if target_seconds == 0.0 {
                if landed >= 1.0 {
                    failure_reason = Some(format!(
                        "restart seek landed at {landed:.2}s instead of < 1.0s"
                    ));
                }
            } else if target_seconds > 2.5 && landed <= 1.0 {
                failure_reason = Some(format!(
                    "seek to {target_seconds:.2}s snapped back near zero ({landed:.2}s)"
                ));
            } else if !seek_landed_within(target_seconds, landed, SEEK_TOLERANCE_SECONDS) {
                failure_reason = Some(format!(
                    "seek to {target_seconds:.2}s landed at {landed:.2}s (outside +/-{SEEK_TOLERANCE_SECONDS:.1}s)"
                ));
            }
        }

        if failure_reason.is_none() {
            match wait_for_advance(
                engine,
                receiver,
                landed,
                0.15,
                Duration::from_secs(6),
                report,
            ) {
                Ok(advanced) => {
                    if target_seconds > 2.5 && advanced <= 1.0 {
                        failure_reason = Some(format!(
                            "playback snapped back to {advanced:.2}s after seek to {target_seconds:.2}s"
                        ));
                    } else {
                        advanced_to_seconds = Some(advanced);
                    }
                }
                Err(error) => failure_reason = Some(error),
            }
        }

        AvproSeekReport {
            label: label.to_owned(),
            target_seconds,
            landed_seconds: Some(landed),
            advanced_to_seconds,
            latency_milliseconds,
            waiting_events,
            passed: failure_reason.is_none(),
            reason: failure_reason,
        }
    }

    fn run_reload_check(
        engine: &IMFMediaEngine,
        receiver: &Receiver<EngineEvent>,
        url: &str,
        report: &mut AvproSimulationReport,
    ) {
        // SAFETY: Pausing before SetSource stops active playback cleanly before reloading the URL.
        let _ = unsafe { engine.Pause() };
        if let Err(error) = load_source(engine, receiver, url, report) {
            report.reload_passed = Some(false);
            report
                .failures
                .push(format!("world reload failed: {error}"));
            return;
        }
        // SAFETY: Play resumes playback on the reloaded source.
        if let Err(error) = unsafe { engine.Play() } {
            report.reload_passed = Some(false);
            report
                .failures
                .push(format!("world reload Play failed: {error}"));
            return;
        }
        // SAFETY: Reading current time right after reload starts gives the baseline position.
        let baseline = sanitize_time(unsafe { engine.GetCurrentTime() });
        match wait_for_advance(engine, receiver, baseline, 0.2, ADVANCE_TIMEOUT, report) {
            Ok(advanced) => {
                report.reload_passed = Some(true);
                report.reload_advanced_seconds = Some(advanced);
            }
            Err(error) => {
                report.reload_passed = Some(false);
                report
                    .failures
                    .push(format!("world reload did not advance playback: {error}"));
            }
        }
    }

    fn wait_for_advance(
        engine: &IMFMediaEngine,
        receiver: &Receiver<EngineEvent>,
        baseline_seconds: f64,
        minimum_delta: f64,
        timeout: Duration,
        report: &mut AvproSimulationReport,
    ) -> Result<f64, String> {
        let started = Instant::now();
        while started.elapsed() < timeout {
            pump_video_tick(engine);
            match receiver.recv_timeout(POLL_SLICE) {
                Ok(event) if event.code == EVENT_ERROR => {
                    capture_media_error(engine, report);
                    return Err(format!(
                        "media engine raised ERROR during playback (param1={}, param2=0x{:x})",
                        event.first_parameter, event.second_parameter
                    ));
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("callback channel closed during playback".to_owned());
                }
            }
            // SAFETY: GetCurrentTime polls current playback progress on a live IMFMediaEngine.
            let current = sanitize_time(unsafe { engine.GetCurrentTime() });
            if current >= baseline_seconds + minimum_delta {
                return Ok(current);
            }
        }
        // SAFETY: Reading final current time for diagnostic reporting after timeout.
        let current = sanitize_time(unsafe { engine.GetCurrentTime() });
        Err(format!(
            "playback did not advance by {minimum_delta:.2}s within {timeout:?} (baseline={baseline_seconds:.2}s, final={current:.2}s)"
        ))
    }

    fn capture_media_error(engine: &IMFMediaEngine, report: &mut AvproSimulationReport) -> bool {
        // SAFETY: GetError queries the current IMFMediaError object if an error occurred.
        if let Ok(media_error) = unsafe { engine.GetError() } {
            // SAFETY: media_error is a valid non-null IMFMediaError COM interface.
            let code = unsafe { media_error.GetErrorCode() };
            // SAFETY: GetExtendedErrorCode returns the underlying HRESULT from IMFMediaError.
            let extended_hresult = match unsafe { media_error.GetExtendedErrorCode() } {
                Ok(()) => 0,
                Err(error) => error.code().0,
            };
            report.media_error_code = Some(code);
            report.extended_error_hresult = Some(extended_hresult);
            return true;
        }
        false
    }

    fn pump_video_tick(engine: &IMFMediaEngine) {
        // SAFETY: OnVideoStreamTick advances frame-server video scheduling without an HWND.
        let _ = unsafe { engine.OnVideoStreamTick() };
    }

    fn drain_events(receiver: &Receiver<EngineEvent>) {
        while receiver.try_recv().is_ok() {}
    }

    fn sanitize_time(raw_seconds: f64) -> f64 {
        if raw_seconds.is_finite() && raw_seconds >= 0.0 {
            raw_seconds
        } else {
            0.0
        }
    }
}
