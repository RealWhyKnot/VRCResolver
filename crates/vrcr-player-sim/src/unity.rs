use crate::report::{UnityOptions, UnitySimulationReport};

#[cfg(not(windows))]
pub fn run(options: &UnityOptions) -> UnitySimulationReport {
    let mut report = UnitySimulationReport::empty(&options.url);
    report
        .failures
        .push("Windows Media Foundation Unity simulator requires Windows".to_owned());
    report
}

#[cfg(windows)]
pub fn run(options: &UnityOptions) -> UnitySimulationReport {
    windows_engine::run(options)
}

#[cfg(windows)]
mod windows_engine {
    use std::time::{Duration, Instant};

    use windows::Win32::Media::MediaFoundation::{
        IMFAttributes, IMFMediaType, IMFSample, IMFSourceReader, MF_MT_FRAME_SIZE,
        MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS,
        MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
        MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
        MF_SOURCE_READER_MEDIASOURCE_CHARACTERISTICS, MF_SOURCE_READERF_ENDOFSTREAM,
        MF_SOURCE_READERF_ERROR, MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType,
        MFCreateSourceReaderFromURL, MFMEDIASOURCE_CAN_SEEK, MFMEDIASOURCE_HAS_SLOW_SEEK,
        MFMEDIASOURCE_IS_LIVE, MFMediaType_Audio, MFMediaType_Video, MFVideoFormat_NV12,
        MFVideoFormat_RGB32,
    };
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows_core::{GUID, HSTRING};

    use crate::media_foundation::{
        elapsed_milliseconds, run_on_worker, seconds_to_ticks, signed_ticks_to_seconds,
        unsigned_ticks_to_seconds,
    };
    use crate::report::{
        SeekStepReport, UnityOptions, UnitySimulationReport, duration_matches,
        validate_unity_seek_landing,
    };

    const FIRST_VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0.cast_unsigned();
    const FIRST_AUDIO_STREAM: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0.cast_unsigned();
    const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0.cast_unsigned();
    const MEDIA_SOURCE_OBJECT: u32 = MF_SOURCE_READER_MEDIASOURCE.0.cast_unsigned();
    const SOURCE_READER_FLAG_ERROR: u32 = MF_SOURCE_READERF_ERROR.0.cast_unsigned();
    const SOURCE_READER_FLAG_END_OF_STREAM: u32 = MF_SOURCE_READERF_ENDOFSTREAM.0.cast_unsigned();
    const MEDIA_SOURCE_IS_LIVE: u32 = MFMEDIASOURCE_IS_LIVE.0.cast_unsigned();
    const MEDIA_SOURCE_CAN_SEEK: u32 = MFMEDIASOURCE_CAN_SEEK.0.cast_unsigned();
    const MEDIA_SOURCE_HAS_SLOW_SEEK: u32 = MFMEDIASOURCE_HAS_SLOW_SEEK.0.cast_unsigned();
    const READ_DEADLINE: Duration = Duration::from_secs(20);

    struct SourceReaderGuard {
        reader: IMFSourceReader,
    }

    impl Drop for SourceReaderGuard {
        fn drop(&mut self) {
            // SAFETY: Flushing all streams before releasing IMFSourceReader cancels pending reads cleanly.
            let _ = unsafe { self.reader.Flush(ALL_STREAMS) };
        }
    }

    struct DecodedBatch {
        sample_count: usize,
        first_timestamp_seconds: Option<f64>,
        last_timestamp_seconds: Option<f64>,
        monotonic: bool,
        end_of_stream: bool,
        error: Option<String>,
    }

    pub(super) fn run(options: &UnityOptions) -> UnitySimulationReport {
        let owned_options = options.clone();
        match run_on_worker(move || run_on_media_thread(&owned_options)) {
            Ok(report) => report,
            Err(error) => {
                let mut report = UnitySimulationReport::empty(&options.url);
                report.failures.push(error);
                report
            }
        }
    }

    fn run_on_media_thread(options: &UnityOptions) -> UnitySimulationReport {
        let mut report = UnitySimulationReport::empty(&options.url);

        let reader_guard = match open_source_reader(&options.url) {
            Ok(reader) => SourceReaderGuard { reader },
            Err(error) => {
                report.failures.push(error);
                return report;
            }
        };
        let reader = &reader_guard.reader;

        match configure_video_stream(reader) {
            Ok(format_name) => {
                report.video_format = format_name.to_owned();
                report.opened = true;
            }
            Err(error) => {
                report.failures.push(error);
                return report;
            }
        }
        report.has_audio = configure_audio_stream(reader).is_ok();

        match query_characteristics(reader) {
            Ok(characteristics) => {
                report.characteristics = characteristics;
                report.can_seek = (characteristics & MEDIA_SOURCE_CAN_SEEK) != 0;
                report.has_slow_seek = (characteristics & MEDIA_SOURCE_HAS_SLOW_SEEK) != 0;
                report.is_live = (characteristics & MEDIA_SOURCE_IS_LIVE) != 0;
            }
            Err(error) => report.failures.push(error),
        }

        match query_duration_seconds(reader) {
            Ok(duration_seconds) => report.duration_seconds = duration_seconds,
            Err(error) => report.failures.push(error),
        }

        match query_frame_size(reader) {
            Ok((width, height)) => {
                report.width = width;
                report.height = height;
            }
            Err(error) => report.failures.push(error),
        }

        validate_metadata(options, &mut report);

        let initial_video = decode_samples(reader, FIRST_VIDEO_STREAM, 10, 80, false);
        report.initial_video_frames = initial_video.sample_count;
        report.initial_monotonic = initial_video.monotonic;
        if let Some(error) = initial_video.error {
            report
                .failures
                .push(format!("initial video decode failed: {error}"));
        }
        if initial_video.sample_count < 10 {
            report.failures.push(format!(
                "initial video decode yielded only {} frames (expected >= 10)",
                initial_video.sample_count
            ));
        }
        if !initial_video.monotonic {
            report
                .failures
                .push("initial video timestamps were not monotonic".to_owned());
        }

        if report.has_audio {
            let initial_audio = decode_samples(reader, FIRST_AUDIO_STREAM, 5, 80, false);
            report.initial_audio_samples = initial_audio.sample_count;
            if let Some(error) = initial_audio.error {
                report
                    .failures
                    .push(format!("initial audio decode failed: {error}"));
            }
            if initial_audio.sample_count < 5 {
                report.failures.push(format!(
                    "initial audio decode yielded only {} samples (expected >= 5)",
                    initial_audio.sample_count
                ));
            }
        }

        if report.duration_seconds > 0.0 {
            run_seek_choreography(reader, &mut report);
        }

        drop(reader_guard);
        report.passed = report.failures.is_empty();
        report
    }

    fn validate_metadata(options: &UnityOptions, report: &mut UnitySimulationReport) {
        if !report.can_seek {
            report.failures.push(format!(
                "media source does not advertise CAN_SEEK (characteristics=0x{:x})",
                report.characteristics
            ));
        }
        if report.has_slow_seek {
            report.failures.push(format!(
                "media source advertises HAS_SLOW_SEEK (characteristics=0x{:x})",
                report.characteristics
            ));
        }
        if report.duration_seconds <= 0.0 {
            report
                .failures
                .push("media source reported zero or missing duration".to_owned());
        }
        if let Some(expected_duration) = options.expected_duration_seconds
            && report.duration_seconds > 0.0
            && !duration_matches(report.duration_seconds, expected_duration)
        {
            report.failures.push(format!(
                "duration {:.2}s did not match expected {:.2}s",
                report.duration_seconds, expected_duration
            ));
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
    }

    struct SeekTarget {
        label: &'static str,
        target_seconds: f64,
        check_audio: bool,
        drain_to_eof: bool,
    }

    fn run_seek_choreography(reader: &IMFSourceReader, report: &mut UnitySimulationReport) {
        let duration = report.duration_seconds;
        let _ = run_standard_seek(reader, report, "late_join_sync", duration * 0.35);
        let _ = run_standard_seek(reader, report, "forward_scrub", duration * 0.75);

        let backward_target = duration * 0.25;
        let backward_anchor = run_standard_seek(reader, report, "backward_scrub", backward_target)
            .filter(|landed| *landed > 1.0)
            .unwrap_or(backward_target);

        let drift_back_target = (backward_anchor - 1.5).max(0.0);
        let drift_back_anchor =
            run_standard_seek(reader, report, "drift_resync_back", drift_back_target)
                .filter(|landed| *landed > 1.0)
                .unwrap_or(drift_back_target);

        let drift_forward_target = (drift_back_anchor + 1.5).min((duration - 0.5).max(0.0));
        let _ = run_standard_seek(reader, report, "drift_resync_forward", drift_forward_target);
        let _ = run_standard_seek(reader, report, "restart_zero", 0.0);
        let _ = run_seek(
            reader,
            report,
            &SeekTarget {
                label: "near_eof",
                target_seconds: (duration - 2.0).max(0.0),
                check_audio: false,
                drain_to_eof: true,
            },
        );
    }

    fn run_standard_seek(
        reader: &IMFSourceReader,
        report: &mut UnitySimulationReport,
        label: &'static str,
        target_seconds: f64,
    ) -> Option<f64> {
        let target = SeekTarget {
            label,
            target_seconds,
            check_audio: report.has_audio,
            drain_to_eof: false,
        };
        run_seek(reader, report, &target)
    }

    fn run_seek(
        reader: &IMFSourceReader,
        report: &mut UnitySimulationReport,
        seek: &SeekTarget,
    ) -> Option<f64> {
        let step = perform_seek(reader, seek, report.duration_seconds);
        let landed = step.landed_seconds;
        if !step.passed {
            let detail = step.reason.as_deref().unwrap_or("seek verification failed");
            report
                .failures
                .push(format!("seek '{}' failed: {detail}", step.label));
        }
        report.seeks.push(step);
        landed
    }

    fn perform_seek(
        reader: &IMFSourceReader,
        seek: &SeekTarget,
        duration_seconds: f64,
    ) -> SeekStepReport {
        let started = Instant::now();
        let position_variant = PROPVARIANT::from(seconds_to_ticks(seek.target_seconds));
        let time_format = GUID::zeroed();
        // SAFETY: time_format and position_variant are valid references for the duration of SetCurrentPosition.
        if let Err(error) = unsafe { reader.SetCurrentPosition(&time_format, &position_variant) } {
            return SeekStepReport {
                label: seek.label.to_owned(),
                target_seconds: seek.target_seconds,
                landed_seconds: None,
                latency_milliseconds: elapsed_milliseconds(started.elapsed()),
                video_frames: 0,
                audio_samples: 0,
                end_of_stream: false,
                monotonic: false,
                passed: false,
                reason: Some(format!("SetCurrentPosition failed: {error}")),
            };
        }

        let video_batch = if seek.drain_to_eof {
            decode_samples(reader, FIRST_VIDEO_STREAM, 1, 2_000, true)
        } else {
            decode_samples(reader, FIRST_VIDEO_STREAM, 5, 80, false)
        };
        let audio_batch = seek
            .check_audio
            .then(|| decode_samples(reader, FIRST_AUDIO_STREAM, 2, 40, false));
        let audio_samples = audio_batch.as_ref().map_or(0, |batch| batch.sample_count);
        let latency_milliseconds = elapsed_milliseconds(started.elapsed());

        let mut reason = evaluate_video_seek(seek, &video_batch, duration_seconds);
        if reason.is_none()
            && let Some(audio) = audio_batch
        {
            if let Some(error) = audio.error {
                reason = Some(format!("audio read error after seek: {error}"));
            } else if audio.sample_count == 0 {
                reason = Some("no audio samples decoded after seek".to_owned());
            }
        }

        SeekStepReport {
            label: seek.label.to_owned(),
            target_seconds: seek.target_seconds,
            landed_seconds: video_batch.first_timestamp_seconds,
            latency_milliseconds,
            video_frames: video_batch.sample_count,
            audio_samples,
            end_of_stream: video_batch.end_of_stream,
            monotonic: video_batch.monotonic,
            passed: reason.is_none(),
            reason,
        }
    }

    fn evaluate_video_seek(
        seek: &SeekTarget,
        video_batch: &DecodedBatch,
        duration_seconds: f64,
    ) -> Option<String> {
        if let Some(error) = &video_batch.error {
            return Some(format!("video read error after seek: {error}"));
        }
        if video_batch.sample_count == 0 {
            return Some("no video frames decoded after seek".to_owned());
        }
        if seek.drain_to_eof && !video_batch.end_of_stream {
            return Some("near-EOF seek did not reach MF_SOURCE_READERF_ENDOFSTREAM".to_owned());
        }
        if !seek.drain_to_eof && video_batch.sample_count < 5 {
            return Some(if video_batch.end_of_stream {
                format!(
                    "video hit premature EOF after {} frames (expected >= 5)",
                    video_batch.sample_count
                )
            } else {
                format!(
                    "video decode yielded only {} frames after seek (expected >= 5)",
                    video_batch.sample_count
                )
            });
        }
        if !video_batch.monotonic {
            return Some("video timestamps after seek were not monotonic".to_owned());
        }
        let Some(landed) = video_batch.first_timestamp_seconds else {
            return Some("no timestamp recorded after seek".to_owned());
        };
        validate_unity_seek_landing(seek.target_seconds, landed, duration_seconds).err()
    }

    fn open_source_reader(url: &str) -> Result<IMFSourceReader, String> {
        let mut attributes_option: Option<IMFAttributes> = None;
        // SAFETY: attributes_option is a valid writable output pointer for MFCreateAttributes.
        unsafe { MFCreateAttributes(&mut attributes_option, 2) }
            .map_err(|error| format!("creating source reader attributes failed: {error}"))?;
        let attributes = attributes_option
            .ok_or_else(|| "MFCreateAttributes returned no attributes object".to_owned())?;
        // SAFETY: MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING is a valid UINT32 attribute key.
        unsafe { attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) }
            .map_err(|error| format!("enabling video processing attribute failed: {error}"))?;

        let wide_url = HSTRING::from(url);
        // SAFETY: wide_url is a valid null-terminated UTF-16 string and attributes is a live IMFAttributes COM object.
        unsafe { MFCreateSourceReaderFromURL(&wide_url, &attributes) }
            .map_err(|error| format!("opening source reader for {url} failed: {error}"))
    }

    fn configure_video_stream(reader: &IMFSourceReader) -> Result<&'static str, String> {
        if set_output_media_type(
            reader,
            FIRST_VIDEO_STREAM,
            &MFMediaType_Video,
            &MFVideoFormat_NV12,
        )
        .is_ok()
        {
            return Ok("NV12");
        }
        set_output_media_type(
            reader,
            FIRST_VIDEO_STREAM,
            &MFMediaType_Video,
            &MFVideoFormat_RGB32,
        )
        .map_err(|error| format!("configuring decoded video stream failed: {error}"))?;
        Ok("RGB32")
    }

    fn configure_audio_stream(reader: &IMFSourceReader) -> Result<(), String> {
        set_output_media_type(
            reader,
            FIRST_AUDIO_STREAM,
            &MFMediaType_Audio,
            &MFAudioFormat_PCM,
        )
    }

    fn set_output_media_type(
        reader: &IMFSourceReader,
        stream_index: u32,
        major_type: &GUID,
        subtype: &GUID,
    ) -> Result<(), String> {
        // SAFETY: MFCreateMediaType has no preconditions once Media Foundation is started.
        let media_type: IMFMediaType = unsafe { MFCreateMediaType() }
            .map_err(|error| format!("creating output media type failed: {error}"))?;
        // SAFETY: major_type and subtype are valid GUID references.
        unsafe { media_type.SetGUID(&MF_MT_MAJOR_TYPE, major_type) }
            .map_err(|error| format!("setting media major type failed: {error}"))?;
        // SAFETY: MF_MT_SUBTYPE and subtype are valid GUID references.
        unsafe { media_type.SetGUID(&MF_MT_SUBTYPE, subtype) }
            .map_err(|error| format!("setting media subtype failed: {error}"))?;
        // SAFETY: media_type is a valid IMFMediaType COM pointer and reserved is null.
        unsafe { reader.SetCurrentMediaType(stream_index, None, &media_type) }
            .map_err(|error| format!("applying output media type failed: {error}"))
    }

    fn query_characteristics(reader: &IMFSourceReader) -> Result<u32, String> {
        // SAFETY: MEDIA_SOURCE_OBJECT and MF_SOURCE_READER_MEDIASOURCE_CHARACTERISTICS are valid presentation attribute arguments.
        let variant = unsafe {
            reader.GetPresentationAttribute(
                MEDIA_SOURCE_OBJECT,
                &MF_SOURCE_READER_MEDIASOURCE_CHARACTERISTICS,
            )
        }
        .map_err(|error| format!("querying media source characteristics failed: {error}"))?;
        u32::try_from(&variant)
            .map_err(|error| format!("decoding characteristics PROPVARIANT failed: {error}"))
    }

    fn query_duration_seconds(reader: &IMFSourceReader) -> Result<f64, String> {
        // SAFETY: MEDIA_SOURCE_OBJECT and MF_PD_DURATION are valid presentation attribute arguments.
        let variant =
            unsafe { reader.GetPresentationAttribute(MEDIA_SOURCE_OBJECT, &MF_PD_DURATION) }
                .map_err(|error| format!("querying presentation duration failed: {error}"))?;
        let duration_ticks = u64::try_from(&variant)
            .map_err(|error| format!("decoding duration PROPVARIANT failed: {error}"))?;
        Ok(unsigned_ticks_to_seconds(duration_ticks))
    }

    fn query_frame_size(reader: &IMFSourceReader) -> Result<(u32, u32), String> {
        // SAFETY: FIRST_VIDEO_STREAM is a valid stream selector on a live IMFSourceReader.
        let media_type = unsafe { reader.GetCurrentMediaType(FIRST_VIDEO_STREAM) }
            .or_else(|_| {
                // SAFETY: FIRST_VIDEO_STREAM and index 0 are valid for querying the native media type.
                unsafe { reader.GetNativeMediaType(FIRST_VIDEO_STREAM, 0) }
            })
            .map_err(|error| format!("reading video media type failed: {error}"))?;
        // SAFETY: MF_MT_FRAME_SIZE is a packed 64-bit width/height attribute on video media types.
        let packed_size = unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE) }
            .map_err(|error| format!("reading video frame size failed: {error}"))?;
        let width = u32::try_from(packed_size >> 32).unwrap_or(0);
        let height = u32::try_from(packed_size & u64::from(u32::MAX)).unwrap_or(0);
        Ok((width, height))
    }

    fn decode_samples(
        reader: &IMFSourceReader,
        stream_index: u32,
        target_samples: usize,
        max_reads: usize,
        drain_to_eof: bool,
    ) -> DecodedBatch {
        let started = Instant::now();
        let mut batch = DecodedBatch {
            sample_count: 0,
            first_timestamp_seconds: None,
            last_timestamp_seconds: None,
            monotonic: true,
            end_of_stream: false,
            error: None,
        };

        for _ in 0..max_reads {
            if started.elapsed() > READ_DEADLINE {
                batch.error = Some("timed out waiting for decoded samples".to_owned());
                break;
            }
            let mut actual_stream = 0u32;
            let mut stream_flags = 0u32;
            let mut timestamp_ticks = 0i64;
            let mut sample_option: Option<IMFSample> = None;
            // SAFETY: All output pointers are distinct valid stack locations for ReadSample.
            let read_result = unsafe {
                reader.ReadSample(
                    stream_index,
                    0,
                    Some(&mut actual_stream),
                    Some(&mut stream_flags),
                    Some(&mut timestamp_ticks),
                    Some(&mut sample_option),
                )
            };
            if let Err(error) = read_result {
                batch.error = Some(format!("ReadSample failed: {error}"));
                break;
            }
            if (stream_flags & SOURCE_READER_FLAG_ERROR) != 0 {
                batch.error = Some("ReadSample reported MF_SOURCE_READERF_ERROR".to_owned());
                break;
            }
            if let Some(media_sample) = sample_option {
                // SAFETY: media_sample is a live IMFSample returned by ReadSample.
                let sample_bytes = unsafe { media_sample.GetTotalLength() }.unwrap_or(0);
                if sample_bytes > 0 {
                    let timestamp_seconds = signed_ticks_to_seconds(timestamp_ticks);
                    if let Some(previous) = batch.last_timestamp_seconds
                        && timestamp_seconds + 0.05 < previous
                    {
                        batch.monotonic = false;
                    }
                    if batch.first_timestamp_seconds.is_none() {
                        batch.first_timestamp_seconds = Some(timestamp_seconds);
                    }
                    batch.last_timestamp_seconds = Some(timestamp_seconds);
                    batch.sample_count += 1;
                }
            }
            if (stream_flags & SOURCE_READER_FLAG_END_OF_STREAM) != 0 {
                batch.end_of_stream = true;
                break;
            }
            if !drain_to_eof && batch.sample_count >= target_samples {
                break;
            }
        }

        batch
    }
}
