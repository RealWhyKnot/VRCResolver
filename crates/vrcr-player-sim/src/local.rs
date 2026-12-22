use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use crate::avpro;
use crate::http_fixture::{FixtureServer, ServeMode};
use crate::report::{AvproOptions, LocalScenarioReport, LocalSuiteReport, UnityOptions};
use crate::unity;

pub(crate) const FIXTURE_DURATION_SECONDS: f64 = 15.0;
pub(crate) const FIXTURE_HEIGHT: u32 = 720;

const MULTI_AUDIO_MASTER_PLAYLIST: &str = "\
#EXTM3U
#EXT-X-VERSION:3
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720,CODECS=\"avc1.4d401f,mp4a.40.2\",AUDIO=\"audio\"
video.m3u8
";

pub async fn run_local_suite() -> Result<LocalSuiteReport, String> {
    let temporary_directory = tempfile::TempDir::new()
        .map_err(|error| format!("creating temporary fixture directory failed: {error}"))?;
    let root_path = temporary_directory.path().to_path_buf();

    log_progress("generating local ffmpeg fixtures");
    let fixture_started = Instant::now();
    let generation_root = root_path.clone();
    tokio::task::spawn_blocking(move || generate_fixtures(&generation_root))
        .await
        .map_err(|error| format!("joining ffmpeg fixture generation task failed: {error}"))??;
    log_progress(&format!(
        "generated local ffmpeg fixtures in {}ms",
        fixture_started.elapsed().as_millis()
    ));

    let server = FixtureServer::start(root_path)
        .await
        .map_err(|error| format!("starting loopback fixture HTTP server failed: {error}"))?;
    log_progress(&format!(
        "started loopback fixture server on 127.0.0.1:{}",
        server.port()
    ));

    let mut scenarios = Vec::with_capacity(4);
    scenarios.push(run_unity_faststart_scenario(&server).await?);
    scenarios.push(run_unity_unseekable_scenario(&server).await?);
    scenarios.push(run_avpro_vod_hls_scenario(&server).await?);
    scenarios.push(run_avpro_multi_audio_hls_scenario(&server).await?);

    log_progress("stopping loopback fixture server");
    server.stop().await;

    let passed = scenarios.iter().all(|scenario| scenario.passed);
    log_progress(&format!("local suite complete (passed={passed})"));
    Ok(LocalSuiteReport { scenarios, passed })
}

async fn run_unity_faststart_scenario(
    server: &FixtureServer,
) -> Result<LocalScenarioReport, String> {
    server.reset_telemetry();
    let url = server.url(ServeMode::Seekable, "seekable.mp4");
    log_progress(&format!("starting scenario unity_faststart_mp4 ({url})"));
    let started = Instant::now();
    let options = UnityOptions {
        url,
        min_height: Some(FIXTURE_HEIGHT),
        expected_duration_seconds: Some(FIXTURE_DURATION_SECONDS),
    };
    let report = tokio::task::spawn_blocking(move || unity::run(&options))
        .await
        .map_err(|error| format!("joining unity faststart task failed: {error}"))?;
    let telemetry = server.telemetry();
    let mut failures = report.failures.clone();
    if telemetry.range_requests == 0 {
        failures.push("server observed zero HTTP Range requests for +faststart MP4".to_owned());
    }
    if telemetry.partial_content_responses == 0 {
        failures.push(
            "server observed zero HTTP 206 Partial Content responses for +faststart MP4".to_owned(),
        );
    }
    let observed_pass = report.passed;
    let passed = observed_pass && failures.is_empty();
    let detail = serde_json::to_value(&report)
        .map_err(|error| format!("serializing unity faststart report failed: {error}"))?;
    let scenario = LocalScenarioReport {
        name: "unity_faststart_mp4".to_owned(),
        expected_pass: true,
        observed_pass,
        passed,
        telemetry,
        detail,
        failures,
    };
    log_scenario_result(&scenario, started);
    Ok(scenario)
}

async fn run_unity_unseekable_scenario(
    server: &FixtureServer,
) -> Result<LocalScenarioReport, String> {
    server.reset_telemetry();
    let url = server.url(ServeMode::Unseekable, "unseekable_fmp4.mp4");
    log_progress(&format!(
        "starting scenario unity_unseekable_fmp4_negative_control ({url})"
    ));
    let started = Instant::now();
    let options = UnityOptions {
        url,
        min_height: Some(FIXTURE_HEIGHT),
        expected_duration_seconds: Some(FIXTURE_DURATION_SECONDS),
    };
    let report = tokio::task::spawn_blocking(move || unity::run(&options))
        .await
        .map_err(|error| format!("joining unity unseekable task failed: {error}"))?;
    let telemetry = server.telemetry();
    let observed_pass = report.passed;
    let mut failures = Vec::new();
    if telemetry.total_requests == 0 {
        failures.push(
            "negative control failed: server observed zero HTTP requests for unseekable fMP4"
                .to_owned(),
        );
    }
    if telemetry.partial_content_responses > 0 {
        failures.push(format!(
            "negative control failed: server emitted {} HTTP 206 responses for unseekable fMP4",
            telemetry.partial_content_responses
        ));
    }
    if !report.opened {
        failures.push(
            "negative control failed: simulator never opened the unseekable fMP4 stream".to_owned(),
        );
    }
    if observed_pass {
        failures.push(
            "negative control failed: simulator accepted an unseekable chunked fMP4 stream"
                .to_owned(),
        );
    } else if report.opened && !report.has_seek_rejection() {
        failures.push(
            "negative control failed: stream failed without a seekability, duration, or seek rejection"
                .to_owned(),
        );
    }
    let passed = failures.is_empty();
    let detail = serde_json::to_value(&report)
        .map_err(|error| format!("serializing unity unseekable report failed: {error}"))?;
    let scenario = LocalScenarioReport {
        name: "unity_unseekable_fmp4_negative_control".to_owned(),
        expected_pass: false,
        observed_pass,
        passed,
        telemetry,
        detail,
        failures,
    };
    log_scenario_result(&scenario, started);
    Ok(scenario)
}

async fn run_avpro_vod_hls_scenario(server: &FixtureServer) -> Result<LocalScenarioReport, String> {
    server.reset_telemetry();
    let url = server.url(ServeMode::Seekable, "hls_vod/index.m3u8");
    log_progress(&format!("starting scenario avpro_vod_hls ({url})"));
    let started = Instant::now();
    let options = AvproOptions {
        url,
        min_height: Some(FIXTURE_HEIGHT),
        live: false,
        expect_audio: true,
    };
    let report = tokio::task::spawn_blocking(move || avpro::run(&options))
        .await
        .map_err(|error| format!("joining avpro vod hls task failed: {error}"))?;
    let telemetry = server.telemetry();
    let observed_pass = report.passed;
    let failures = report.failures.clone();
    let detail = serde_json::to_value(&report)
        .map_err(|error| format!("serializing avpro vod hls report failed: {error}"))?;
    let scenario = LocalScenarioReport {
        name: "avpro_vod_hls".to_owned(),
        expected_pass: true,
        observed_pass,
        passed: observed_pass,
        telemetry,
        detail,
        failures,
    };
    log_scenario_result(&scenario, started);
    Ok(scenario)
}

async fn run_avpro_multi_audio_hls_scenario(
    server: &FixtureServer,
) -> Result<LocalScenarioReport, String> {
    server.reset_telemetry();
    let url = server.url(ServeMode::Seekable, "hls_multi_audio/master.m3u8");
    log_progress(&format!(
        "starting scenario avpro_multi_audio_vod_hls ({url})"
    ));
    let started = Instant::now();
    let options = AvproOptions {
        url,
        min_height: Some(FIXTURE_HEIGHT),
        live: false,
        expect_audio: true,
    };
    let report = tokio::task::spawn_blocking(move || avpro::run(&options))
        .await
        .map_err(|error| format!("joining avpro multi-audio hls task failed: {error}"))?;
    let telemetry = server.telemetry();
    let observed_pass = report.passed;
    let failures = report.failures.clone();
    let passed = observed_pass && failures.is_empty();
    let detail = serde_json::to_value(&report)
        .map_err(|error| format!("serializing avpro multi-audio hls report failed: {error}"))?;
    let scenario = LocalScenarioReport {
        name: "avpro_multi_audio_vod_hls".to_owned(),
        expected_pass: true,
        observed_pass,
        passed,
        telemetry,
        detail,
        failures,
    };
    log_scenario_result(&scenario, started);
    Ok(scenario)
}

pub(crate) fn log_scenario_result(scenario: &LocalScenarioReport, started: Instant) {
    log_progress(&format!(
        "finished scenario {} (passed={}, expected_pass={}, observed_pass={}, elapsed_ms={}, failures={})",
        scenario.name,
        scenario.passed,
        scenario.expected_pass,
        scenario.observed_pass,
        started.elapsed().as_millis(),
        scenario.failures.len()
    ));
}

pub(crate) fn log_progress(message: &str) {
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "[vrcr-player-sim] {message}");
    let _ = stderr.flush();
}

pub(crate) fn generate_fixtures(root: &Path) -> Result<(), String> {
    let seekable_mp4 = root.join("seekable.mp4");
    let unseekable_fmp4 = root.join("unseekable_fmp4.mp4");
    let hls_vod_directory = root.join("hls_vod");
    let hls_multi_directory = root.join("hls_multi_audio");

    std::fs::create_dir_all(&hls_vod_directory)
        .map_err(|error| format!("creating hls_vod directory failed: {error}"))?;
    std::fs::create_dir_all(&hls_multi_directory)
        .map_err(|error| format!("creating hls_multi_audio directory failed: {error}"))?;

    let seekable_path = path_text(&seekable_mp4)?;
    let unseekable_path = path_text(&unseekable_fmp4)?;
    let hls_vod_segment = path_text(&hls_vod_directory.join("segment_%03d.ts"))?;
    let hls_vod_index = path_text(&hls_vod_directory.join("index.m3u8"))?;
    let multi_video_segment = path_text(&hls_multi_directory.join("video_%03d.ts"))?;
    let multi_video_playlist = path_text(&hls_multi_directory.join("video.m3u8"))?;
    let multi_audio_segment = path_text(&hls_multi_directory.join("audio_%03d.ts"))?;
    let multi_audio_playlist = path_text(&hls_multi_directory.join("audio.m3u8"))?;

    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1280x720:rate=30:duration=15",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=15,volume=0",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-profile:v",
        "main",
        "-level",
        "3.1",
        "-g",
        "30",
        "-keyint_min",
        "30",
        "-sc_threshold",
        "0",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-ac",
        "2",
        "-ar",
        "48000",
        "-movflags",
        "+faststart",
        &seekable_path,
    ])?;

    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-i",
        &seekable_path,
        "-c",
        "copy",
        "-movflags",
        "frag_keyframe+empty_moov+default_base_moof+delay_moov",
        &unseekable_path,
    ])?;

    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-i",
        &seekable_path,
        "-c",
        "copy",
        "-f",
        "hls",
        "-hls_time",
        "2",
        "-hls_playlist_type",
        "vod",
        "-hls_segment_filename",
        &hls_vod_segment,
        &hls_vod_index,
    ])?;

    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-i",
        &seekable_path,
        "-an",
        "-c:v",
        "copy",
        "-f",
        "hls",
        "-hls_time",
        "2",
        "-hls_playlist_type",
        "vod",
        "-hls_segment_filename",
        &multi_video_segment,
        &multi_video_playlist,
    ])?;

    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-i",
        &seekable_path,
        "-vn",
        "-c:a",
        "copy",
        "-f",
        "hls",
        "-hls_time",
        "2",
        "-hls_playlist_type",
        "vod",
        "-hls_segment_filename",
        &multi_audio_segment,
        &multi_audio_playlist,
    ])?;

    std::fs::write(
        hls_multi_directory.join("master.m3u8"),
        MULTI_AUDIO_MASTER_PLAYLIST,
    )
    .map_err(|error| format!("writing multi-audio master.m3u8 failed: {error}"))?;

    Ok(())
}

pub(crate) fn run_ffmpeg(arguments: &[&str]) -> Result<(), String> {
    let mut command = Command::new("ffmpeg");
    command.args(arguments);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .output()
        .map_err(|error| format!("spawning ffmpeg failed (ensure ffmpeg is on PATH): {error}"))?;
    if !output.status.success() {
        let stderr_text = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "ffmpeg exited with status {}: {}",
            output.status,
            stderr_text.trim()
        ));
    }
    Ok(())
}

pub(crate) fn path_text(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("fixture path is not valid UTF-8: {}", path.display()))
}
