use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use url::{Host, Url};
use vrcr_shared::first_party::FirstPartyPolicy;

use crate::report::ServerHealthReport;

pub(crate) const LOCAL_SERVER_UPSTREAM_HOST: &str = "local-server.vrcresolver.com";
const HEALTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const EXTERNAL_HEALTH_TIMEOUT: Duration = Duration::from_secs(10);
const SPAWN_READY_TIMEOUT: Duration = Duration::from_secs(20);
const SPAWN_POLL_INTERVAL: Duration = Duration::from_millis(150);
const CHILD_STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct ManagedServerGuard {
    child: Child,
    base_url: String,
    _data_directory: tempfile::TempDir,
}

impl ManagedServerGuard {
    pub(crate) async fn spawn(binary_path: &Path) -> Result<Self, String> {
        let port = allocate_loopback_port().await?;
        let data_directory = tempfile::TempDir::new()
            .map_err(|error| format!("creating local server data directory failed: {error}"))?;
        let log_directory = data_directory.path().join("logs");
        std::fs::create_dir_all(&log_directory)
            .map_err(|error| format!("creating local server log directory failed: {error}"))?;
        let base_url = format!("http://127.0.0.1:{port}");

        let mut command = Command::new(binary_path);
        command
            .arg("--urls")
            .arg(&base_url)
            .env("ASPNETCORE_URLS", &base_url)
            .env("VRCRESOLVER_LOG_DIR", &log_directory)
            .current_dir(data_directory.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let child = command.spawn().map_err(|error| {
            format!(
                "spawning local server '{}' failed: {error}",
                binary_path.display()
            )
        })?;
        Ok(Self {
            child,
            base_url,
            _data_directory: data_directory,
        })
    }

    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    #[cfg(test)]
    fn data_directory_path(&self) -> &Path {
        self._data_directory.path()
    }

    pub(crate) async fn stop(mut self) {
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(CHILD_STOP_TIMEOUT, self.child.wait()).await;
    }
}

impl Drop for ManagedServerGuard {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedProbe {
    pub(crate) target_url: String,
    pub(crate) override_address: Option<SocketAddr>,
    pub(crate) use_avpro: bool,
    pub(crate) is_live: bool,
    pub(crate) file_name: String,
}

pub(crate) fn prepare_probe_target(
    raw_probe_url: &str,
    server_base_url: Option<&str>,
) -> Result<PreparedProbe, String> {
    let trimmed = raw_probe_url.trim();
    let candidate = if trimmed.starts_with('/') {
        let base = server_base_url.ok_or_else(|| {
            "relative --probe-url requires --server-url or --server-bin".to_owned()
        })?;
        format!("{}{trimmed}", base.trim_end_matches('/'))
    } else {
        trimmed.to_owned()
    };

    let mut parsed = Url::parse(&candidate)
        .map_err(|error| format!("parsing --probe-url '{candidate}' failed: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "unsupported --probe-url scheme '{}' (expected http or https)",
            parsed.scheme()
        ));
    }

    let loopback_address = match parsed.host() {
        Some(Host::Ipv4(address)) if address.is_loopback() => Some(IpAddr::V4(address)),
        Some(Host::Ipv6(address)) if address.is_loopback() => Some(IpAddr::V6(address)),
        Some(Host::Domain(domain)) if domain.eq_ignore_ascii_case("localhost") => {
            Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
        }
        _ => None,
    };

    let override_address = if let Some(ip_address) = loopback_address {
        let port = parsed.port_or_known_default().unwrap_or(80);
        parsed
            .set_host(Some(LOCAL_SERVER_UPSTREAM_HOST))
            .map_err(|error| format!("rewriting loopback --probe-url host failed: {error}"))?;
        Some(SocketAddr::new(ip_address, port))
    } else {
        None
    };

    let policy = FirstPartyPolicy::default();
    if !policy.is_playback_proxy(&parsed) {
        return Err(format!(
            "--probe-url '{trimmed}' must target a first-party /api/proxy or /api/stream playback route"
        ));
    }

    let is_stream_route = parsed
        .path()
        .to_ascii_lowercase()
        .starts_with("/api/stream");
    let extension = policy.trust_gateway_extension(parsed.as_str());
    let use_avpro = extension.eq_ignore_ascii_case("m3u8") || is_stream_route;
    let resolved_extension = if extension.is_empty() {
        if is_stream_route { "m3u8" } else { "mp4" }
    } else if is_stream_route && extension.eq_ignore_ascii_case("bin") {
        "m3u8"
    } else {
        extension
    };
    let file_name = format!("probe.{resolved_extension}");

    Ok(PreparedProbe {
        target_url: parsed.to_string(),
        override_address,
        use_avpro,
        is_live: is_stream_route,
        file_name,
    })
}

pub(crate) fn build_health_client(tls: rustls::ClientConfig) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(HEALTH_REQUEST_TIMEOUT)
        .build()
        .map_err(|error| format!("building server health HTTP client failed: {error}"))
}

fn build_health_url(server_url: &str) -> Result<String, String> {
    let mut parsed = Url::parse(server_url)
        .map_err(|error| format!("parsing server URL '{server_url}' failed: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "unsupported server URL scheme '{}' (expected http or https)",
            parsed.scheme()
        ));
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.set_path("/health");
    Ok(parsed.to_string())
}

async fn check_health_once(
    client: &reqwest::Client,
    health_url: &str,
    timeout: Duration,
) -> Result<u16, String> {
    let response = client
        .get(health_url)
        .timeout(timeout)
        .send()
        .await
        .map_err(|error| format!("GET {health_url} failed: {error}"))?;
    Ok(response.status().as_u16())
}

pub(crate) async fn probe_existing_server_health(
    client: &reqwest::Client,
    server_url: &str,
) -> ServerHealthReport {
    let started = Instant::now();
    let health_url = match build_health_url(server_url) {
        Ok(health_url) => health_url,
        Err(error) => {
            return ServerHealthReport {
                url: server_url.to_owned(),
                spawned: false,
                status_code: None,
                elapsed_milliseconds: elapsed_milliseconds(started.elapsed()),
                passed: false,
                error: Some(error),
            };
        }
    };
    match check_health_once(client, &health_url, EXTERNAL_HEALTH_TIMEOUT).await {
        Ok(200) => ServerHealthReport {
            url: health_url,
            spawned: false,
            status_code: Some(200),
            elapsed_milliseconds: elapsed_milliseconds(started.elapsed()),
            passed: true,
            error: None,
        },
        Ok(status_code) => ServerHealthReport {
            url: health_url,
            spawned: false,
            status_code: Some(status_code),
            elapsed_milliseconds: elapsed_milliseconds(started.elapsed()),
            passed: false,
            error: Some(format!("expected HTTP 200 from /health, got {status_code}")),
        },
        Err(error) => ServerHealthReport {
            url: health_url,
            spawned: false,
            status_code: None,
            elapsed_milliseconds: elapsed_milliseconds(started.elapsed()),
            passed: false,
            error: Some(error),
        },
    }
}

pub(crate) async fn wait_for_spawned_server_health(
    client: &reqwest::Client,
    managed_server: &mut ManagedServerGuard,
) -> ServerHealthReport {
    let started = Instant::now();
    let health_url = match build_health_url(&managed_server.base_url) {
        Ok(health_url) => health_url,
        Err(error) => {
            return ServerHealthReport {
                url: managed_server.base_url.clone(),
                spawned: true,
                status_code: None,
                elapsed_milliseconds: elapsed_milliseconds(started.elapsed()),
                passed: false,
                error: Some(error),
            };
        }
    };
    let mut last_status: Option<u16> = None;
    let mut last_error: Option<String> = None;

    while started.elapsed() < SPAWN_READY_TIMEOUT {
        match managed_server.child.try_wait() {
            Ok(Some(status)) => {
                return ServerHealthReport {
                    url: health_url,
                    spawned: true,
                    status_code: last_status,
                    elapsed_milliseconds: elapsed_milliseconds(started.elapsed()),
                    passed: false,
                    error: Some(format!(
                        "spawned local server exited before /health returned 200 ({status})"
                    )),
                };
            }
            Err(error) => {
                return ServerHealthReport {
                    url: health_url,
                    spawned: true,
                    status_code: last_status,
                    elapsed_milliseconds: elapsed_milliseconds(started.elapsed()),
                    passed: false,
                    error: Some(format!(
                        "checking spawned server process status failed: {error}"
                    )),
                };
            }
            Ok(None) => {}
        }

        match check_health_once(client, &health_url, HEALTH_REQUEST_TIMEOUT).await {
            Ok(200) => {
                return ServerHealthReport {
                    url: health_url,
                    spawned: true,
                    status_code: Some(200),
                    elapsed_milliseconds: elapsed_milliseconds(started.elapsed()),
                    passed: true,
                    error: None,
                };
            }
            Ok(status_code) => {
                last_status = Some(status_code);
                last_error = Some(format!("/health returned HTTP {status_code}"));
            }
            Err(error) => {
                last_error = Some(error);
            }
        }
        tokio::time::sleep(SPAWN_POLL_INTERVAL).await;
    }

    ServerHealthReport {
        url: health_url,
        spawned: true,
        status_code: last_status,
        elapsed_milliseconds: elapsed_milliseconds(started.elapsed()),
        passed: false,
        error: Some(format!(
            "timed out waiting {}s for spawned server /health 200 ({})",
            SPAWN_READY_TIMEOUT.as_secs(),
            last_error.unwrap_or_else(|| "no response".to_owned())
        )),
    }
}

async fn allocate_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|error| format!("allocating ephemeral loopback port failed: {error}"))?;
    let address = listener
        .local_addr()
        .map_err(|error| format!("reading allocated loopback port failed: {error}"))?;
    Ok(address.port())
}

pub(crate) fn elapsed_milliseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use vrcr_watchdog::mesh::connect::platform_tls;

    use super::*;

    #[test]
    fn prepare_probe_target_rewrites_loopback_and_validates_first_party_paths() {
        let loopback =
            prepare_probe_target("http://127.0.0.1:8080/api/proxy/video.mp4?q=abc", None)
                .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            loopback,
            PreparedProbe {
                target_url: "http://local-server.vrcresolver.com:8080/api/proxy/video.mp4?q=abc"
                    .to_owned(),
                override_address: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 8080))),
                use_avpro: false,
                is_live: false,
                file_name: "probe.mp4".to_owned(),
            }
        );

        let relative_hls =
            prepare_probe_target("/api/stream/playlist.m3u8", Some("http://127.0.0.1:9090"))
                .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            relative_hls,
            PreparedProbe {
                target_url: "http://local-server.vrcresolver.com:9090/api/stream/playlist.m3u8"
                    .to_owned(),
                override_address: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 9090))),
                use_avpro: true,
                is_live: true,
                file_name: "probe.m3u8".to_owned(),
            }
        );

        let extensionless_stream =
            prepare_probe_target("/API/STREAM/session-42", Some("http://127.0.0.1:9090"))
                .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            extensionless_stream,
            PreparedProbe {
                target_url: "http://local-server.vrcresolver.com:9090/API/STREAM/session-42"
                    .to_owned(),
                override_address: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 9090))),
                use_avpro: true,
                is_live: true,
                file_name: "probe.m3u8".to_owned(),
            }
        );

        let remote =
            prepare_probe_target("https://us1.vrcresolver.com/api/proxy?q=hls-token", None)
                .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(remote.override_address, None);
        assert!(remote.use_avpro);
        assert!(!remote.is_live);
        assert_eq!(remote.file_name, "probe.m3u8");

        assert!(prepare_probe_target("/api/proxy/video.mp4", None).is_err());
        let health_error = prepare_probe_target("http://127.0.0.1:8080/health", None)
            .err()
            .unwrap_or_else(|| panic!("expected /health probe URL to be rejected"));
        assert!(health_error.contains("http://127.0.0.1:8080/health"));
        assert!(!health_error.contains(LOCAL_SERVER_UPSTREAM_HOST));
        assert!(prepare_probe_target("https://example.test/api/proxy/video.mp4", None).is_err());
    }

    async fn spawn_single_status_server(status_line: &'static str) -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let port = listener
            .local_addr()
            .unwrap_or_else(|error| panic!("{error}"))
            .port();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = [0u8; 1024];
                let _ = stream.read(&mut buffer).await;
                let reply = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        port
    }

    #[tokio::test]
    async fn health_check_reports_pass_for_200_and_fail_for_503_or_redirect() {
        let tls = platform_tls().unwrap_or_else(|error| panic!("{error}"));
        let client = build_health_client(Arc::unwrap_or_clone(tls))
            .unwrap_or_else(|error| panic!("{error}"));

        let healthy_port = spawn_single_status_server("200 OK").await;
        let healthy = probe_existing_server_health(
            &client,
            &format!("http://127.0.0.1:{healthy_port}/ignored?foo=bar#frag"),
        )
        .await;
        assert!(healthy.passed);
        assert_eq!(
            healthy.url,
            format!("http://127.0.0.1:{healthy_port}/health")
        );
        assert_eq!(healthy.status_code, Some(200));
        assert_eq!(healthy.error, None);

        let degraded_port = spawn_single_status_server("503 Service Unavailable").await;
        let degraded =
            probe_existing_server_health(&client, &format!("http://127.0.0.1:{degraded_port}"))
                .await;
        assert!(!degraded.passed);
        assert_eq!(degraded.status_code, Some(503));
        assert!(degraded.error.is_some());

        let redirect_port = spawn_single_status_server("302 Found\r\nLocation: /other").await;
        let redirect =
            probe_existing_server_health(&client, &format!("http://127.0.0.1:{redirect_port}"))
                .await;
        assert!(!redirect.passed);
        assert_eq!(redirect.status_code, Some(302));
        assert!(redirect.error.is_some());
    }

    #[tokio::test]
    async fn managed_server_guard_detects_early_exit_and_cleans_data_directory() {
        let tls = platform_tls().unwrap_or_else(|error| panic!("{error}"));
        let client = build_health_client(Arc::unwrap_or_clone(tls))
            .unwrap_or_else(|error| panic!("{error}"));
        let current_executable = std::env::current_exe().unwrap_or_else(|error| panic!("{error}"));

        let mut guard = ManagedServerGuard::spawn(&current_executable)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(guard.base_url().starts_with("http://127.0.0.1:"));
        let data_directory_path = guard.data_directory_path().to_path_buf();
        assert!(data_directory_path.exists());
        assert!(data_directory_path.join("logs").exists());

        let started = Instant::now();
        let health = wait_for_spawned_server_health(&client, &mut guard).await;
        assert!(!health.passed);
        assert!(health.spawned);
        assert!(
            started.elapsed() < SPAWN_READY_TIMEOUT / 2,
            "early exit should fail fast without waiting for full spawn timeout"
        );
        let error_text = health
            .error
            .as_deref()
            .unwrap_or_else(|| panic!("expected error message for early server exit"));
        assert!(
            error_text.contains("exited before /health returned 200"),
            "unexpected early exit error: {error_text}"
        );

        guard.stop().await;
        assert!(!data_directory_path.exists());
    }
}
