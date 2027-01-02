use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Instant, SystemTime};

use vrcr_shared::console::Console;
use vrcr_shared::first_party::FirstPartyPolicy;
use vrcr_shared::log::Log;
use vrcr_watchdog::clock;
use vrcr_watchdog::mesh::connect::platform_tls;
use vrcr_watchdog::relay::server::{RelayConfig, RelayDependencies, RelayServer, play_url};
use vrcr_watchdog::relay::upstream::ReqwestUpstream;
use vrcr_watchdog::relay::{HitchDetector, RelayActivity, Upstream};
use vrcr_watchdog::stats::Stats;

use crate::avpro;
use crate::http_fixture::{FixtureServer, ServeMode};
use crate::local::{
    FIXTURE_DURATION_SECONDS, FIXTURE_HEIGHT, generate_fixtures, log_progress, log_scenario_result,
    path_text, run_ffmpeg,
};
use crate::report::{
    AvproOptions, HttpTelemetrySnapshot, LocalScenarioReport, ServerHealthReport,
    ServerStackOptions, ServerStackReport, UnityOptions,
};
use crate::server_sidecar::{
    LOCAL_SERVER_UPSTREAM_HOST, ManagedServerGuard, PreparedProbe, build_health_client,
    elapsed_milliseconds, prepare_probe_target, probe_existing_server_health,
    wait_for_spawned_server_health,
};
use crate::unity;

const FIXTURE_UPSTREAM_HOST: &str = "fixture.vrcresolver.com";
const HLS_1080_HEIGHT: u32 = 1080;

struct RelayAvproScenario {
    scenario_name: &'static str,
    play_id: &'static str,
    playlist_file: &'static str,
    relative_path: &'static str,
    min_height: u32,
}

pub async fn run_server_stack(options: &ServerStackOptions) -> Result<ServerStackReport, String> {
    let tls_shared =
        platform_tls().map_err(|error| format!("initializing TLS verifier failed: {error}"))?;
    let health_tls = rustls::ClientConfig::clone(tls_shared.as_ref());
    let relay_tls = Arc::unwrap_or_clone(tls_shared);
    let health_client = build_health_client(health_tls)?;

    let temporary_directory = tempfile::TempDir::new()
        .map_err(|error| format!("creating temporary fixture directory failed: {error}"))?;
    let root_path = temporary_directory.path().to_path_buf();

    log_progress("generating server-stack ffmpeg fixtures (720p MP4/fMP4/multi-audio + 1080p HLS)");
    let fixture_started = Instant::now();
    let generation_root = root_path.clone();
    tokio::task::spawn_blocking(move || generate_server_stack_fixtures(&generation_root))
        .await
        .map_err(|error| format!("joining ffmpeg fixture generation task failed: {error}"))??;
    log_progress(&format!(
        "generated server-stack fixtures in {}ms",
        elapsed_milliseconds(fixture_started.elapsed())
    ));

    let mut managed_server: Option<ManagedServerGuard> = None;
    let mut server_base_url: Option<String> = None;
    let server_health = if let Some(binary_path) = options.server_binary.as_deref() {
        log_progress(&format!(
            "spawning local server sidecar from {}",
            binary_path.display()
        ));
        let mut spawned = ManagedServerGuard::spawn(binary_path).await?;
        let health = wait_for_spawned_server_health(&health_client, &mut spawned).await;
        server_base_url = Some(spawned.base_url().to_owned());
        managed_server = Some(spawned);
        Some(health)
    } else if let Some(server_url) = options.server_url.as_deref() {
        log_progress(&format!("checking local server health at {server_url}"));
        let health = probe_existing_server_health(&health_client, server_url).await;
        server_base_url = Some(server_url.trim_end_matches('/').to_owned());
        Some(health)
    } else {
        None
    };

    let prepared_probe = options
        .probe_url
        .as_deref()
        .map(|raw_probe| prepare_probe_target(raw_probe, server_base_url.as_deref()));

    let suite_result =
        run_stack_with_fixtures(root_path, relay_tls, prepared_probe, server_health).await;

    if let Some(spawned) = managed_server {
        log_progress("stopping spawned local server sidecar");
        spawned.stop().await;
    }

    suite_result
}

async fn run_stack_with_fixtures(
    root_path: PathBuf,
    relay_tls: rustls::ClientConfig,
    prepared_probe: Option<Result<PreparedProbe, String>>,
    server_health: Option<ServerHealthReport>,
) -> Result<ServerStackReport, String> {
    let fixture_server = FixtureServer::start(root_path)
        .await
        .map_err(|error| format!("starting loopback fixture HTTP server failed: {error}"))?;
    let fixture_port = fixture_server.port();
    log_progress(&format!(
        "started loopback fixture server on 127.0.0.1:{fixture_port}"
    ));

    let relay_result = run_stack_with_relay(
        &fixture_server,
        fixture_port,
        relay_tls,
        prepared_probe,
        server_health,
    )
    .await;

    log_progress("stopping loopback fixture server");
    fixture_server.stop().await;

    relay_result
}

async fn run_stack_with_relay(
    fixture_server: &FixtureServer,
    fixture_port: u16,
    relay_tls: rustls::ClientConfig,
    prepared_probe: Option<Result<PreparedProbe, String>>,
    server_health: Option<ServerHealthReport>,
) -> Result<ServerStackReport, String> {
    let mut overrides = vec![(FIXTURE_UPSTREAM_HOST, fixture_server.local_address())];
    if let Some(Ok(probe)) = &prepared_probe
        && let Some(address) = probe.override_address
    {
        overrides.push((LOCAL_SERVER_UPSTREAM_HOST, address));
    }

    let upstream: Arc<dyn Upstream> = Arc::new(
        ReqwestUpstream::with_overrides(relay_tls, &overrides)
            .map_err(|error| format!("configuring relay upstream client failed: {error}"))?,
    );
    let stats = Arc::new(Stats::new(SystemTime::now()));
    let dependencies = RelayDependencies {
        recovery: Default::default(),
        upstream,
        policy: Arc::new(RwLock::new(FirstPartyPolicy::default())),
        activity: Arc::new(RelayActivity::new()),
        hitch: Arc::new(HitchDetector::new()),
        stats: Arc::clone(&stats),
        manifests: Arc::default(),
        now: clock::system(),
        console: Console::sink(),
        log: Log::disabled(),
    };
    let relay = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .map_err(|error| format!("starting local watchdog relay server failed: {error}"))?;
    let relay_port = relay.port();
    log_progress(&format!(
        "started real vrcr-watchdog relay server on 127.0.0.1:{relay_port}"
    ));

    let scenarios_result = async {
        let mut scenarios = Vec::with_capacity(5);
        scenarios.push(run_relay_unity_faststart_scenario(fixture_server, &relay, &stats).await?);
        scenarios.push(run_relay_unity_unseekable_scenario(fixture_server, &relay, &stats).await?);
        scenarios.push(
            run_relay_avpro_scenario(
                fixture_server,
                &relay,
                &stats,
                &RelayAvproScenario {
                    scenario_name: "relay_avpro_vod_hls",
                    play_id: "simavprovod",
                    playlist_file: "index.m3u8",
                    relative_path: "hls_vod_1080p/index.m3u8",
                    min_height: HLS_1080_HEIGHT,
                },
            )
            .await?,
        );
        scenarios.push(
            run_relay_avpro_scenario(
                fixture_server,
                &relay,
                &stats,
                &RelayAvproScenario {
                    scenario_name: "relay_avpro_multi_audio_vod_hls",
                    play_id: "simavpromulti",
                    playlist_file: "master.m3u8",
                    relative_path: "hls_multi_audio/master.m3u8",
                    min_height: FIXTURE_HEIGHT,
                },
            )
            .await?,
        );
        if let Some(probe_result) = prepared_probe {
            scenarios.push(run_relay_probe_scenario(&relay, &stats, probe_result).await?);
        }
        Ok::<Vec<LocalScenarioReport>, String>(scenarios)
    }
    .await;

    log_progress("stopping relay server");
    relay.stop().await;

    let scenarios = scenarios_result?;
    let activity = stats.activity();
    let health_passed = server_health.as_ref().is_none_or(|health| health.passed);
    let passed = health_passed && scenarios.iter().all(|scenario| scenario.passed);
    log_progress(&format!("server-stack suite complete (passed={passed})"));

    Ok(ServerStackReport {
        relay_port,
        fixture_port,
        relay_requests_total: activity.relay_requests,
        relay_bytes_total: activity.relay_bytes,
        server_health,
        scenarios,
        passed,
    })
}

async fn run_relay_unity_faststart_scenario(
    fixture_server: &FixtureServer,
    relay: &RelayServer,
    stats: &Stats,
) -> Result<LocalScenarioReport, String> {
    fixture_server.reset_telemetry();
    let relay_before = stats.activity().relay_requests;
    let origin_url =
        fixture_server.proxy_url(FIXTURE_UPSTREAM_HOST, ServeMode::Seekable, "seekable.mp4");
    let playback_url = play_url(
        relay.port(),
        relay.scheme(),
        "simunityfast",
        "seekable.mp4",
        &origin_url,
    );
    log_progress(&format!(
        "starting scenario relay_unity_faststart_mp4 ({playback_url})"
    ));
    let started = Instant::now();
    let options = UnityOptions {
        url: playback_url,
        min_height: Some(FIXTURE_HEIGHT),
        expected_duration_seconds: Some(FIXTURE_DURATION_SECONDS),
    };
    let report = tokio::task::spawn_blocking(move || unity::run(&options))
        .await
        .map_err(|error| format!("joining relay unity faststart task failed: {error}"))?;
    let telemetry = fixture_server.telemetry();
    let relay_delta = stats.activity().relay_requests.saturating_sub(relay_before);
    let mut failures = report.failures.clone();
    if relay_delta == 0 {
        failures.push("watchdog relay observed zero requests for +faststart MP4".to_owned());
    }
    if telemetry.range_requests == 0 {
        failures.push(
            "origin observed zero HTTP Range requests through relay for +faststart MP4".to_owned(),
        );
    }
    if telemetry.partial_content_responses == 0 {
        failures.push(
            "origin observed zero HTTP 206 Partial Content responses through relay for +faststart MP4"
                .to_owned(),
        );
    }
    let observed_pass = report.passed;
    let passed = observed_pass && failures.is_empty();
    let detail = serde_json::to_value(&report)
        .map_err(|error| format!("serializing relay unity faststart report failed: {error}"))?;
    let scenario = LocalScenarioReport {
        name: "relay_unity_faststart_mp4".to_owned(),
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

async fn run_relay_unity_unseekable_scenario(
    fixture_server: &FixtureServer,
    relay: &RelayServer,
    stats: &Stats,
) -> Result<LocalScenarioReport, String> {
    fixture_server.reset_telemetry();
    let relay_before = stats.activity().relay_requests;
    let origin_url = fixture_server.proxy_url(
        FIXTURE_UPSTREAM_HOST,
        ServeMode::Unseekable,
        "unseekable_fmp4.mp4",
    );
    let playback_url = play_url(
        relay.port(),
        relay.scheme(),
        "simunitybad",
        "unseekable_fmp4.mp4",
        &origin_url,
    );
    log_progress(&format!(
        "starting scenario relay_unity_unseekable_fmp4_negative_control ({playback_url})"
    ));
    let started = Instant::now();
    let options = UnityOptions {
        url: playback_url,
        min_height: Some(FIXTURE_HEIGHT),
        expected_duration_seconds: Some(FIXTURE_DURATION_SECONDS),
    };
    let report = tokio::task::spawn_blocking(move || unity::run(&options))
        .await
        .map_err(|error| format!("joining relay unity unseekable task failed: {error}"))?;
    let telemetry = fixture_server.telemetry();
    let relay_delta = stats.activity().relay_requests.saturating_sub(relay_before);
    let observed_pass = report.passed;
    let mut failures = Vec::new();
    if relay_delta == 0 {
        failures.push(
            "negative control failed: watchdog relay observed zero requests for unseekable fMP4"
                .to_owned(),
        );
    }
    if telemetry.total_requests == 0 {
        failures.push(
            "negative control failed: origin observed zero HTTP requests through relay".to_owned(),
        );
    }
    if telemetry.partial_content_responses > 0 {
        failures.push(format!(
            "negative control failed: origin emitted {} HTTP 206 responses for unseekable fMP4",
            telemetry.partial_content_responses
        ));
    }
    if !report.opened {
        failures.push(
            "negative control failed: simulator never opened unseekable fMP4 through relay"
                .to_owned(),
        );
    }
    if observed_pass {
        failures.push(
            "negative control failed: simulator accepted unseekable chunked fMP4 through relay"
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
        .map_err(|error| format!("serializing relay unity unseekable report failed: {error}"))?;
    let scenario = LocalScenarioReport {
        name: "relay_unity_unseekable_fmp4_negative_control".to_owned(),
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

async fn run_relay_avpro_scenario(
    fixture_server: &FixtureServer,
    relay: &RelayServer,
    stats: &Stats,
    definition: &RelayAvproScenario,
) -> Result<LocalScenarioReport, String> {
    fixture_server.reset_telemetry();
    let relay_before = stats.activity().relay_requests;
    let origin_url = fixture_server.proxy_url(
        FIXTURE_UPSTREAM_HOST,
        ServeMode::Seekable,
        definition.relative_path,
    );
    let playback_url = play_url(
        relay.port(),
        relay.scheme(),
        definition.play_id,
        definition.playlist_file,
        &origin_url,
    );
    log_progress(&format!(
        "starting scenario {} ({playback_url})",
        definition.scenario_name
    ));
    let started = Instant::now();
    let options = AvproOptions {
        url: playback_url,
        min_height: Some(definition.min_height),
        live: false,
        expect_audio: true,
    };
    let scenario_name = definition.scenario_name;
    let report = tokio::task::spawn_blocking(move || avpro::run(&options))
        .await
        .map_err(|error| format!("joining {scenario_name} task failed: {error}"))?;
    let telemetry = fixture_server.telemetry();
    let relay_delta = stats.activity().relay_requests.saturating_sub(relay_before);
    let mut failures = report.failures.clone();
    if relay_delta == 0 {
        failures.push(format!(
            "watchdog relay observed zero requests for {scenario_name}"
        ));
    }
    if telemetry.total_requests == 0 {
        failures.push(format!(
            "origin observed zero HTTP requests through relay for {scenario_name}"
        ));
    }
    let observed_pass = report.passed;
    let passed = observed_pass && failures.is_empty();
    let detail = serde_json::to_value(&report)
        .map_err(|error| format!("serializing {scenario_name} report failed: {error}"))?;
    let scenario = LocalScenarioReport {
        name: scenario_name.to_owned(),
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

async fn run_relay_probe_scenario(
    relay: &RelayServer,
    stats: &Stats,
    probe_result: Result<PreparedProbe, String>,
) -> Result<LocalScenarioReport, String> {
    let started = Instant::now();
    let probe = match probe_result {
        Ok(probe) => probe,
        Err(reason) => {
            let scenario = LocalScenarioReport {
                name: "relay_live_probe".to_owned(),
                expected_pass: true,
                observed_pass: false,
                passed: false,
                telemetry: HttpTelemetrySnapshot::default(),
                detail: serde_json::Value::Null,
                failures: vec![reason],
            };
            log_scenario_result(&scenario, started);
            return Ok(scenario);
        }
    };

    let relay_before = stats.activity().relay_requests;
    let playback_url = play_url(
        relay.port(),
        relay.scheme(),
        "simprobe",
        &probe.file_name,
        &probe.target_url,
    );
    log_progress(&format!(
        "starting scenario relay_live_probe ({playback_url})"
    ));

    let (observed_pass, mut failures, detail) = if probe.use_avpro {
        let options = AvproOptions {
            url: playback_url,
            min_height: None,
            live: probe.is_live,
            expect_audio: false,
        };
        let report = tokio::task::spawn_blocking(move || avpro::run(&options))
            .await
            .map_err(|error| format!("joining relay live probe avpro task failed: {error}"))?;
        let detail = serde_json::to_value(&report).map_err(|error| {
            format!("serializing relay live probe avpro report failed: {error}")
        })?;
        (report.passed, report.failures, detail)
    } else {
        let options = UnityOptions {
            url: playback_url,
            min_height: None,
            expected_duration_seconds: None,
        };
        let report = tokio::task::spawn_blocking(move || unity::run(&options))
            .await
            .map_err(|error| format!("joining relay live probe unity task failed: {error}"))?;
        let detail = serde_json::to_value(&report).map_err(|error| {
            format!("serializing relay live probe unity report failed: {error}")
        })?;
        (report.passed, report.failures, detail)
    };

    let relay_delta = stats.activity().relay_requests.saturating_sub(relay_before);
    if relay_delta == 0 {
        failures.push("watchdog relay observed zero requests for --probe-url".to_owned());
    }
    let passed = observed_pass && failures.is_empty();
    let scenario = LocalScenarioReport {
        name: "relay_live_probe".to_owned(),
        expected_pass: true,
        observed_pass,
        passed,
        telemetry: HttpTelemetrySnapshot::default(),
        detail,
        failures,
    };
    log_scenario_result(&scenario, started);
    Ok(scenario)
}

fn generate_server_stack_fixtures(root: &Path) -> Result<(), String> {
    generate_fixtures(root)?;
    let hls_1080_directory = root.join("hls_vod_1080p");
    std::fs::create_dir_all(&hls_1080_directory)
        .map_err(|error| format!("creating hls_vod_1080p directory failed: {error}"))?;
    let segment_pattern = path_text(&hls_1080_directory.join("segment_%03d.ts"))?;
    let index_playlist = path_text(&hls_1080_directory.join("index.m3u8"))?;
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=30:duration=15",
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
        "4.0",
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
        "-f",
        "hls",
        "-hls_time",
        "2",
        "-hls_playlist_type",
        "vod",
        "-hls_segment_filename",
        &segment_pattern,
        &index_playlist,
    ])
}
