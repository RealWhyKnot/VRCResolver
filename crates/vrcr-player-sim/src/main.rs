use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use url::Url;
use vrcr_player_sim::avpro;
use vrcr_player_sim::local;
use vrcr_player_sim::report::{
    AvproOptions, AvproSimulationReport, LocalSuiteReport, ServerStackOptions, ServerStackReport,
    UnityOptions, UnitySimulationReport,
};
use vrcr_player_sim::server_stack;
use vrcr_player_sim::unity;

#[derive(Debug, PartialEq)]
enum Command {
    Unity {
        options: UnityOptions,
        expect_seek_fail: bool,
    },
    Avpro(AvproOptions),
    Local,
    ServerStack(ServerStackOptions),
}

#[tokio::main]
async fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse_arguments(&arguments) {
        Ok(command) => command,
        Err(error) => {
            write_stderr(&format!("error: {error}\n\n{}", usage()));
            return ExitCode::FAILURE;
        }
    };

    match command {
        Command::Unity {
            options,
            expect_seek_fail,
        } => {
            let report = match tokio::task::spawn_blocking(move || unity::run(&options)).await {
                Ok(report) => report,
                Err(error) => {
                    write_stderr(&format!("unity simulator task panicked: {error}"));
                    return ExitCode::FAILURE;
                }
            };
            let succeeded = unity_command_succeeded(&report, expect_seek_fail);
            emit_unity_summary(&report, expect_seek_fail);
            exit_code(succeeded)
        }
        Command::Avpro(options) => {
            let report = match tokio::task::spawn_blocking(move || avpro::run(&options)).await {
                Ok(report) => report,
                Err(error) => {
                    write_stderr(&format!("avpro simulator task panicked: {error}"));
                    return ExitCode::FAILURE;
                }
            };
            let succeeded = report.passed;
            emit_avpro_summary(&report);
            exit_code(succeeded)
        }
        Command::Local => match local::run_local_suite().await {
            Ok(report) => {
                let succeeded = report.passed;
                emit_local_summary(&report);
                exit_code(succeeded)
            }
            Err(error) => {
                write_stderr(&format!("local suite failed: {error}"));
                ExitCode::FAILURE
            }
        },
        Command::ServerStack(options) => match server_stack::run_server_stack(&options).await {
            Ok(report) => {
                let succeeded = report.passed;
                emit_server_stack_summary(&report);
                exit_code(succeeded)
            }
            Err(error) => {
                write_stderr(&format!("server-stack suite failed: {error}"));
                ExitCode::FAILURE
            }
        },
    }
}

fn parse_arguments(arguments: &[String]) -> Result<Command, String> {
    let Some((subcommand, remaining)) = arguments.split_first() else {
        return Err(
            "missing subcommand (expected unity, avpro, local, or server-stack)".to_owned(),
        );
    };
    match subcommand.as_str() {
        "unity" => parse_unity_arguments(remaining),
        "avpro" => parse_avpro_arguments(remaining),
        "local" => {
            if !remaining.is_empty() {
                return Err(format!(
                    "unexpected arguments for local: {}",
                    remaining.join(" ")
                ));
            }
            Ok(Command::Local)
        }
        "server-stack" => parse_server_stack_arguments(remaining),
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

fn parse_unity_arguments(arguments: &[String]) -> Result<Command, String> {
    let mut target_url: Option<String> = None;
    let mut min_height: Option<u32> = None;
    let mut expected_duration_seconds: Option<f64> = None;
    let mut expect_seek_fail = false;

    let mut index = 0usize;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--url" => {
                let value = next_value(arguments, &mut index, "--url")?;
                validate_http_url(&value)?;
                target_url = Some(value);
            }
            "--min-height" => {
                let value = next_value(arguments, &mut index, "--min-height")?;
                let parsed: u32 = value
                    .parse()
                    .map_err(|error| format!("invalid --min-height '{value}': {error}"))?;
                min_height = Some(parsed);
            }
            "--expected-duration" => {
                let value = next_value(arguments, &mut index, "--expected-duration")?;
                let parsed: f64 = value
                    .parse()
                    .map_err(|error| format!("invalid --expected-duration '{value}': {error}"))?;
                if !parsed.is_finite() || parsed <= 0.0 {
                    return Err("--expected-duration must be a positive finite number".to_owned());
                }
                expected_duration_seconds = Some(parsed);
            }
            "--expect-seek-fail" => expect_seek_fail = true,
            other => return Err(format!("unknown flag '{other}' for unity")),
        }
        index += 1;
    }

    let url = target_url.ok_or_else(|| "missing required --url for unity".to_owned())?;
    Ok(Command::Unity {
        options: UnityOptions {
            url,
            min_height,
            expected_duration_seconds,
        },
        expect_seek_fail,
    })
}

fn parse_avpro_arguments(arguments: &[String]) -> Result<Command, String> {
    let mut target_url: Option<String> = None;
    let mut min_height: Option<u32> = None;
    let mut live = false;
    let mut expect_audio = false;

    let mut index = 0usize;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--url" => {
                let value = next_value(arguments, &mut index, "--url")?;
                validate_http_url(&value)?;
                target_url = Some(value);
            }
            "--min-height" => {
                let value = next_value(arguments, &mut index, "--min-height")?;
                let parsed: u32 = value
                    .parse()
                    .map_err(|error| format!("invalid --min-height '{value}': {error}"))?;
                min_height = Some(parsed);
            }
            "--live" => live = true,
            "--expect-audio" => expect_audio = true,
            other => return Err(format!("unknown flag '{other}' for avpro")),
        }
        index += 1;
    }

    let url = target_url.ok_or_else(|| "missing required --url for avpro".to_owned())?;
    Ok(Command::Avpro(AvproOptions {
        url,
        min_height,
        live,
        expect_audio,
    }))
}

fn parse_server_stack_arguments(arguments: &[String]) -> Result<Command, String> {
    let mut server_url: Option<String> = None;
    let mut server_binary: Option<PathBuf> = None;
    let mut probe_url: Option<String> = None;

    let mut index = 0usize;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--server-url" => {
                let value = next_value(arguments, &mut index, "--server-url")?;
                validate_server_base_url(&value)?;
                server_url = Some(value);
            }
            "--server-bin" => {
                let value = next_value(arguments, &mut index, "--server-bin")?;
                if value.trim().is_empty() {
                    return Err("--server-bin must be a non-empty path".to_owned());
                }
                server_binary = Some(PathBuf::from(value));
            }
            "--probe-url" => {
                let value = next_value(arguments, &mut index, "--probe-url")?;
                if !value.starts_with('/') {
                    validate_http_url(&value)?;
                }
                probe_url = Some(value);
            }
            other => return Err(format!("unknown flag '{other}' for server-stack")),
        }
        index += 1;
    }

    if server_url.is_some() && server_binary.is_some() {
        return Err("cannot specify both --server-url and --server-bin".to_owned());
    }
    if probe_url
        .as_deref()
        .is_some_and(|value| value.starts_with('/'))
        && server_url.is_none()
        && server_binary.is_none()
    {
        return Err("relative --probe-url requires --server-url or --server-bin".to_owned());
    }

    Ok(Command::ServerStack(ServerStackOptions {
        server_url,
        server_binary,
        probe_url,
    }))
}

fn next_value(arguments: &[String], index: &mut usize, flag: &str) -> Result<String, String> {
    *index += 1;
    arguments
        .get(*index)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn validate_http_url(raw_url: &str) -> Result<(), String> {
    let parsed =
        Url::parse(raw_url).map_err(|error| format!("invalid URL '{raw_url}': {error}"))?;
    match parsed.scheme() {
        "http" | "https" => Ok(()),
        scheme => Err(format!(
            "unsupported URL scheme '{scheme}' (expected http or https)"
        )),
    }
}

fn validate_server_base_url(raw_url: &str) -> Result<(), String> {
    let parsed =
        Url::parse(raw_url).map_err(|error| format!("invalid URL '{raw_url}': {error}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        scheme => {
            return Err(format!(
                "unsupported URL scheme '{scheme}' (expected http or https)"
            ));
        }
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(format!(
            "--server-url '{raw_url}' must not include a query string or fragment"
        ));
    }
    Ok(())
}

fn unity_command_succeeded(report: &UnitySimulationReport, expect_seek_fail: bool) -> bool {
    if expect_seek_fail {
        report.opened && !report.passed
    } else {
        report.passed
    }
}

fn emit_unity_summary(report: &UnitySimulationReport, expect_seek_fail: bool) {
    let json = serde_json::to_string_pretty(report)
        .unwrap_or_else(|error| format!("{{\"serialization_error\":\"{error}\"}}"));
    let succeeded = unity_command_succeeded(report, expect_seek_fail);
    let verdict = if succeeded { "PASS" } else { "FAIL" };
    let mode = if expect_seek_fail {
        "unity (expect-seek-fail)"
    } else {
        "unity"
    };
    write_stdout(&format!(
        "{json}\n\n[{verdict}] {mode}: {}x{} ({}) duration={:.2}s can_seek={} slow_seek={} audio={} seeks={}/{} failures={}",
        report.width,
        report.height,
        report.video_format,
        report.duration_seconds,
        report.can_seek,
        report.has_slow_seek,
        report.has_audio,
        report.seeks.iter().filter(|step| step.passed).count(),
        report.seeks.len(),
        report.failures.len()
    ));
}

fn emit_avpro_summary(report: &AvproSimulationReport) {
    let json = serde_json::to_string_pretty(report)
        .unwrap_or_else(|error| format!("{{\"serialization_error\":\"{error}\"}}"));
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    write_stdout(&format!(
        "{json}\n\n[{verdict}] avpro: {}x{} duration={:.2}s audio={} seekable_ranges={} seeks={}/{} reload={:?} failures={}",
        report.width,
        report.height,
        report.duration_seconds,
        report.has_audio,
        report.seekable_ranges,
        report.seeks.iter().filter(|step| step.passed).count(),
        report.seeks.len(),
        report.reload_passed,
        report.failures.len()
    ));
}

fn emit_local_summary(report: &LocalSuiteReport) {
    let json = serde_json::to_string_pretty(report)
        .unwrap_or_else(|error| format!("{{\"serialization_error\":\"{error}\"}}"));
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let passed_count = report
        .scenarios
        .iter()
        .filter(|scenario| scenario.passed)
        .count();
    let mut summary = format!(
        "{json}\n\n[{verdict}] local suite: {passed_count}/{} scenarios passed",
        report.scenarios.len()
    );
    for scenario in &report.scenarios {
        let status = if scenario.passed { "PASS" } else { "FAIL" };
        let _ = std::fmt::Write::write_fmt(
            &mut summary,
            format_args!(
                "\n  - [{status}] {} (expected_pass={}, observed_pass={}, range_requests={}, partial_206={})",
                scenario.name,
                scenario.expected_pass,
                scenario.observed_pass,
                scenario.telemetry.range_requests,
                scenario.telemetry.partial_content_responses
            ),
        );
    }
    write_stdout(&summary);
}

fn emit_server_stack_summary(report: &ServerStackReport) {
    let json = serde_json::to_string_pretty(report)
        .unwrap_or_else(|error| format!("{{\"serialization_error\":\"{error}\"}}"));
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let passed_count = report
        .scenarios
        .iter()
        .filter(|scenario| scenario.passed)
        .count();
    let mut summary = format!(
        "{json}\n\n[{verdict}] server-stack: {passed_count}/{} scenarios passed (relay_port={}, fixture_port={}, relay_requests={}, relay_bytes={})",
        report.scenarios.len(),
        report.relay_port,
        report.fixture_port,
        report.relay_requests_total,
        report.relay_bytes_total
    );
    if let Some(health) = &report.server_health {
        let status = if health.passed { "PASS" } else { "FAIL" };
        let _ = std::fmt::Write::write_fmt(
            &mut summary,
            format_args!(
                "\n  - [{status}] server_health (url={}, spawned={}, status={:?}, elapsed_ms={})",
                health.url, health.spawned, health.status_code, health.elapsed_milliseconds
            ),
        );
    }
    for scenario in &report.scenarios {
        let status = if scenario.passed { "PASS" } else { "FAIL" };
        let _ = std::fmt::Write::write_fmt(
            &mut summary,
            format_args!(
                "\n  - [{status}] {} (expected_pass={}, observed_pass={}, range_requests={}, partial_206={})",
                scenario.name,
                scenario.expected_pass,
                scenario.observed_pass,
                scenario.telemetry.range_requests,
                scenario.telemetry.partial_content_responses
            ),
        );
    }
    write_stdout(&summary);
}

fn write_stdout(text: &str) {
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{text}");
}

fn write_stderr(text: &str) {
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "{text}");
}

fn exit_code(passed: bool) -> ExitCode {
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn usage() -> &'static str {
    "Usage:\n  vrcr-player-sim unity --url <URL> [--min-height <N>] [--expected-duration <SEC>] [--expect-seek-fail]\n  vrcr-player-sim avpro --url <URL> [--min-height <N>] [--live] [--expect-audio]\n  vrcr-player-sim local\n  vrcr-player-sim server-stack [--server-url <URL>] [--server-bin <PATH>] [--probe-url <URL>]"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(values: &[&str]) -> Vec<String> {
        values.iter().map(|text| (*text).to_owned()).collect()
    }

    #[test]
    fn cli_parses_unity_avpro_and_local_commands() {
        let unity = parse_arguments(&owned(&[
            "unity",
            "--url",
            "http://127.0.0.1:8080/video.mp4",
            "--min-height",
            "720",
            "--expected-duration",
            "15.0",
            "--expect-seek-fail",
        ]))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            unity,
            Command::Unity {
                options: UnityOptions {
                    url: "http://127.0.0.1:8080/video.mp4".to_owned(),
                    min_height: Some(720),
                    expected_duration_seconds: Some(15.0),
                },
                expect_seek_fail: true,
            }
        );

        let avpro = parse_arguments(&owned(&[
            "avpro",
            "--url",
            "https://example.test/index.m3u8",
            "--min-height",
            "1080",
            "--live",
            "--expect-audio",
        ]))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            avpro,
            Command::Avpro(AvproOptions {
                url: "https://example.test/index.m3u8".to_owned(),
                min_height: Some(1080),
                live: true,
                expect_audio: true,
            })
        );

        assert_eq!(
            parse_arguments(&owned(&["local"])).unwrap_or_else(|error| panic!("{error}")),
            Command::Local
        );

        assert_eq!(
            parse_arguments(&owned(&["server-stack"])).unwrap_or_else(|error| panic!("{error}")),
            Command::ServerStack(ServerStackOptions::default())
        );

        assert_eq!(
            parse_arguments(&owned(&[
                "server-stack",
                "--server-url",
                "http://127.0.0.1:8080",
                "--probe-url",
                "/api/proxy/video.mp4?q=test",
            ]))
            .unwrap_or_else(|error| panic!("{error}")),
            Command::ServerStack(ServerStackOptions {
                server_url: Some("http://127.0.0.1:8080".to_owned()),
                server_binary: None,
                probe_url: Some("/api/proxy/video.mp4?q=test".to_owned()),
            })
        );

        assert_eq!(
            parse_arguments(&owned(&[
                "server-stack",
                "--server-bin",
                "C:/tools/vrcr-server.exe",
                "--probe-url",
                "https://us1.vrcresolver.com/api/proxy?q=live",
            ]))
            .unwrap_or_else(|error| panic!("{error}")),
            Command::ServerStack(ServerStackOptions {
                server_url: None,
                server_binary: Some(PathBuf::from("C:/tools/vrcr-server.exe")),
                probe_url: Some("https://us1.vrcresolver.com/api/proxy?q=live".to_owned()),
            })
        );
    }

    #[test]
    fn cli_rejects_missing_or_invalid_arguments() {
        assert!(parse_arguments(&owned(&[])).is_err());
        assert!(parse_arguments(&owned(&["unknown"])).is_err());
        assert!(parse_arguments(&owned(&["unity"])).is_err());
        assert!(parse_arguments(&owned(&["unity", "--url", "file:///C:/a.mp4"])).is_err());
        assert!(parse_arguments(&owned(&["avpro", "--url", "not-a-url"])).is_err());
        assert!(parse_arguments(&owned(&["local", "--extra"])).is_err());
        assert!(parse_arguments(&owned(&["server-stack", "--unknown"])).is_err());
        assert!(parse_arguments(&owned(&["server-stack", "--server-url"])).is_err());
        assert!(
            parse_arguments(&owned(&["server-stack", "--server-url", "ftp://127.0.0.1"])).is_err()
        );
        assert!(
            parse_arguments(&owned(&[
                "server-stack",
                "--server-url",
                "http://127.0.0.1:8080?foo=bar"
            ]))
            .is_err()
        );
        assert!(
            parse_arguments(&owned(&[
                "server-stack",
                "--server-url",
                "http://127.0.0.1:8080#section"
            ]))
            .is_err()
        );
        assert!(parse_arguments(&owned(&["server-stack", "--server-bin", "   "])).is_err());
        assert!(
            parse_arguments(&owned(&[
                "server-stack",
                "--server-url",
                "http://127.0.0.1:8080",
                "--server-bin",
                "C:/tools/vrcr-server.exe",
            ]))
            .is_err()
        );
        assert!(
            parse_arguments(&owned(&[
                "server-stack",
                "--probe-url",
                "/api/proxy/video.mp4"
            ]))
            .is_err()
        );
        assert!(
            parse_arguments(&owned(&["server-stack", "--probe-url", "file:///C:/a.mp4"])).is_err()
        );
    }
}
