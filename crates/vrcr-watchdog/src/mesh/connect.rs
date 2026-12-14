use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use url::{Host, Url};

use vrcr_shared::wire::{
    HEADER_ACCEPT_FORMATS, HEADER_CLIENT_ID, HEADER_CLIENT_KIND, HEADER_WELCOME_HASH,
    SUBPROTOCOL_V3, SUBPROTOCOL_V4_NATIVE, SUBPROTOCOL_V5, format as wire_format,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpgradeHeaders {
    pub client_id: Option<String>,
    pub welcome_hash: Option<String>,
}

pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_RESPONSE_HEAD_BYTES: usize = 16 * 1024;
#[cfg(test)]
const PER_ADDRESS_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(250);

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<Transport: AsyncRead + AsyncWrite + Unpin + Send> Io for Transport {}

pub type Socket = WebSocketStream<Box<dyn Io>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Dns,
    Tcp,
    Upgrade,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dns => "dns",
            Self::Tcp => "tcp",
            Self::Upgrade => "upgrade",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Probe {
    pub phase: Phase,
    pub dns_ms: Option<u64>,
    pub tcp_ms: Option<u64>,
}

impl Probe {
    pub fn timings(&self) -> String {
        let mut parts = Vec::with_capacity(2);
        if let Some(ms) = self.dns_ms {
            parts.push(format!("dns {ms} ms"));
        }
        if let Some(ms) = self.tcp_ms {
            parts.push(format!("tcp {ms} ms"));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join(", "))
        }
    }
}

#[derive(Debug)]
pub enum ConnectError {
    Url(String),
    Dns(io::Error),
    Tcp(io::Error),
    Tls(io::Error),
    Handshake(String),
}

impl ConnectError {
    pub fn describe(&self) -> String {
        match self {
            Self::Url(message) => format!("UrlError: {message}"),
            Self::Dns(error) => format!("DnsError: {error}"),
            Self::Tcp(error) => format!("TcpError: {error}"),
            Self::Tls(error) => format!("TlsError: {error}"),
            Self::Handshake(message) => format!("HandshakeError: {message}"),
        }
    }
}

pub struct Opened {
    pub socket: Socket,
    pub subprotocol: Option<String>,
}

static PLATFORM_TLS: OnceLock<Arc<ClientConfig>> = OnceLock::new();

pub fn platform_tls() -> Result<Arc<ClientConfig>, String> {
    if let Some(cached) = PLATFORM_TLS.get() {
        return Ok(Arc::clone(cached));
    }
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("select TLS protocol versions: {error}"))?
        .with_platform_verifier()
        .map_err(|error| format!("configure platform certificate verifier: {error}"))?
        .with_no_client_auth();
    let shared = Arc::new(config);
    let _ = PLATFORM_TLS.set(Arc::clone(&shared));
    Ok(shared)
}

fn ms_since(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub async fn open(
    url: &str,
    user_agent: &str,
    deadline: Instant,
    tls: impl FnOnce() -> Result<Arc<ClientConfig>, String>,
    probe: &mut Probe,
) -> Result<Opened, ConnectError> {
    open_with_headers(
        url,
        user_agent,
        &UpgradeHeaders::default(),
        deadline,
        tls,
        probe,
    )
    .await
}

pub async fn open_with_headers(
    url: &str,
    user_agent: &str,
    headers: &UpgradeHeaders,
    deadline: Instant,
    tls: impl FnOnce() -> Result<Arc<ClientConfig>, String>,
    probe: &mut Probe,
) -> Result<Opened, ConnectError> {
    let parsed = Url::parse(url).map_err(|error| ConnectError::Url(error.to_string()))?;
    let secure = match parsed.scheme() {
        "wss" => true,
        "ws" => false,
        other => return Err(ConnectError::Url(format!("unsupported scheme {other}"))),
    };
    let host = match parsed.host() {
        Some(Host::Domain(detail)) => detail.to_owned(),
        Some(Host::Ipv4(ipv4_addr)) => ipv4_addr.to_string(),
        Some(Host::Ipv6(ipv6_addr)) => ipv6_addr.to_string(),
        None => return Err(ConnectError::Url("missing host".to_owned())),
    };
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if secure { 443 } else { 80 });

    probe.phase = Phase::Dns;
    let started = Instant::now();
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(ConnectError::Dns)?
        .collect();
    probe.dns_ms = Some(ms_since(started));
    if addrs.is_empty() {
        return Err(ConnectError::Dns(io::Error::new(
            io::ErrorKind::NotFound,
            "no addresses for host",
        )));
    }

    probe.phase = Phase::Tcp;
    let started = Instant::now();
    let tcp = connect_any(&addrs, deadline)
        .await
        .map_err(ConnectError::Tcp)?;
    let _ = tcp.set_nodelay(true);
    probe.tcp_ms = Some(ms_since(started));

    probe.phase = Phase::Upgrade;
    let stream: Box<dyn Io> = if secure {
        let config = tls().map_err(|text| ConnectError::Tls(io::Error::other(text)))?;
        let name = ServerName::try_from(host.clone()).map_err(|error| {
            ConnectError::Tls(io::Error::new(io::ErrorKind::InvalidInput, error))
        })?;
        let tls_stream = TlsConnector::from(config)
            .connect(name, tcp)
            .await
            .map_err(ConnectError::Tls)?;
        Box::new(tls_stream)
    } else {
        Box::new(tcp)
    };

    let mut target = parsed.path().to_owned();
    if let Some(query) = parsed.query() {
        target.push('?');
        target.push_str(query);
    }
    let host_header = match parsed.port() {
        Some(position) => format!("{}:{position}", parsed.host_str().unwrap_or_default()),
        None => parsed.host_str().unwrap_or_default().to_owned(),
    };
    let (stream, leftover, subprotocol) =
        handshake(stream, &target, &host_header, user_agent, headers).await?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    let socket =
        WebSocketStream::from_partially_read(stream, leftover, Role::Client, Some(config)).await;
    Ok(Opened {
        socket,
        subprotocol,
    })
}

#[cfg(test)]
fn address_connect_limit(index: usize, total: usize, remaining: Duration) -> Duration {
    if index + 1 < total {
        PER_ADDRESS_CONNECT_TIMEOUT.min(remaining)
    } else {
        remaining
    }
}

fn interleave_addresses(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let first_is_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    let mut primary = addrs
        .iter()
        .copied()
        .filter(|addr| addr.is_ipv6() == first_is_v6);
    let mut secondary = addrs
        .iter()
        .copied()
        .filter(|addr| addr.is_ipv6() != first_is_v6);
    let mut ordered = Vec::with_capacity(addrs.len());
    loop {
        match (primary.next(), secondary.next()) {
            (Some(first), Some(second)) => {
                ordered.push(first);
                ordered.push(second);
            }
            (Some(first), None) => ordered.push(first),
            (None, Some(second)) => ordered.push(second),
            (None, None) => break,
        }
    }
    ordered
}

async fn connect_any(addrs: &[SocketAddr], deadline: Instant) -> io::Result<TcpStream> {
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no addresses for host",
        ));
    }
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "connect deadline exceeded",
        ));
    }
    if addrs.len() == 1 {
        return match tokio::time::timeout_at(deadline, TcpStream::connect(addrs[0])).await {
            Ok(result) => result,
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "address connect timed out",
            )),
        };
    }
    let ordered = interleave_addresses(addrs);
    let mut attempts = tokio::task::JoinSet::new();
    let mut next_index = 0usize;
    let mut last_error: Option<io::Error> = None;

    let first_addr = ordered[next_index];
    next_index += 1;
    attempts.spawn(async move { TcpStream::connect(first_addr).await });

    loop {
        let now = Instant::now();
        if now >= deadline {
            attempts.abort_all();
            return Err(last_error.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "connect deadline exceeded")
            }));
        }
        if next_index < ordered.len() {
            let stagger = (now + HAPPY_EYEBALLS_DELAY).min(deadline);
            tokio::select! {
                biased;
                joined = attempts.join_next(), if !attempts.is_empty() => {
                    match joined {
                        Some(Ok(Ok(stream))) => {
                            attempts.abort_all();
                            return Ok(stream);
                        }
                        Some(Ok(Err(error))) => {
                            last_error = Some(error);
                            let addr = ordered[next_index];
                            next_index += 1;
                            attempts.spawn(async move { TcpStream::connect(addr).await });
                        }
                        Some(Err(_)) | None => {
                            let addr = ordered[next_index];
                            next_index += 1;
                            attempts.spawn(async move { TcpStream::connect(addr).await });
                        }
                    }
                }
                () = tokio::time::sleep_until(stagger) => {
                    let addr = ordered[next_index];
                    next_index += 1;
                    attempts.spawn(async move { TcpStream::connect(addr).await });
                }
            }
        } else if !attempts.is_empty() {
            tokio::select! {
                biased;
                joined = attempts.join_next() => {
                    match joined {
                        Some(Ok(Ok(stream))) => {
                            attempts.abort_all();
                            return Ok(stream);
                        }
                        Some(Ok(Err(error))) => last_error = Some(error),
                        Some(Err(_)) | None => {}
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    attempts.abort_all();
                    return Err(last_error.unwrap_or_else(|| {
                        io::Error::new(io::ErrorKind::TimedOut, "connect deadline exceeded")
                    }));
                }
            }
        } else {
            return Err(last_error.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "no addresses for host")
            }));
        }
    }
}

pub fn upgrade_request(target: &str, host: &str, user_agent: &str, key: &str) -> String {
    format!(
        "GET {target} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Protocol: {SUBPROTOCOL_V3}\r\nUser-Agent: {user_agent}\r\n\r\n"
    )
}

pub fn upgrade_request_with_headers(
    target: &str,
    host: &str,
    user_agent: &str,
    key: &str,
    headers: &UpgradeHeaders,
) -> String {
    use std::fmt::Write as _;
    let formats = wire_format::PREFERENCE.join(",");
    let mut request = String::with_capacity(384);
    let _ = write!(
        request,
        "GET {target} HTTP/1.1\r\n\
         Host: {host}\r\n\
         Connection: Upgrade\r\n\
         Upgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Protocol: {SUBPROTOCOL_V5}, {SUBPROTOCOL_V4_NATIVE}, {SUBPROTOCOL_V3}\r\n\
         {HEADER_CLIENT_KIND}: native\r\n\
         {HEADER_ACCEPT_FORMATS}: {formats}\r\n\
         User-Agent: {user_agent}\r\n"
    );
    if let Some(client_id) = headers
        .client_id
        .as_deref()
        .filter(|value| is_safe_header_value(value))
    {
        let _ = write!(request, "{HEADER_CLIENT_ID}: {client_id}\r\n");
    }
    if let Some(hash) = headers
        .welcome_hash
        .as_deref()
        .filter(|value| is_safe_header_value(value))
    {
        let _ = write!(request, "{HEADER_WELCOME_HASH}: {hash}\r\n");
    }
    request.push_str("\r\n");
    request
}

fn is_safe_header_value(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| matches!(byte, 0x20..=0x7e) && byte != b'\r' && byte != b'\n')
}

async fn handshake(
    mut stream: Box<dyn Io>,
    target: &str,
    host: &str,
    user_agent: &str,
    headers: &UpgradeHeaders,
) -> Result<(Box<dyn Io>, Vec<u8>, Option<String>), ConnectError> {
    let key = generate_key();
    let request = upgrade_request_with_headers(target, host, user_agent, &key, headers);
    let io_err = |error: io::Error| ConnectError::Handshake(error.to_string());
    stream.write_all(request.as_bytes()).await.map_err(io_err)?;
    stream.flush().await.map_err(io_err)?;

    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let head_end = loop {
        if let Some(end) = find_head_end(&buffer) {
            break end;
        }
        if buffer.len() > MAX_RESPONSE_HEAD_BYTES {
            return Err(ConnectError::Handshake(
                "upgrade response headers too large".to_owned(),
            ));
        }
        let count = stream.read(&mut chunk).await.map_err(io_err)?;
        if count == 0 {
            return Err(ConnectError::Handshake(
                "connection closed during the upgrade".to_owned(),
            ));
        }
        buffer.extend_from_slice(&chunk[..count]);
    };
    let leftover = buffer.split_off(head_end);
    let head = String::from_utf8_lossy(&buffer).into_owned();
    let subprotocol = check_upgrade_response(&head, &key).map_err(ConnectError::Handshake)?;
    Ok((stream, leftover, subprotocol))
}

fn find_head_end(buffer: &[u8]) -> Option<usize> {
    let mut offset = 0;
    while let Some(found) = memchr::memchr(b'\r', &buffer[offset..]) {
        let start = offset + found;
        if buffer.get(start..start + 4) == Some(b"\r\n\r\n") {
            return Some(start + 4);
        }
        offset = start + 1;
    }
    None
}

pub fn check_upgrade_response(head: &str, key: &str) -> Result<Option<String>, String> {
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or_default();
    let code = status.split_whitespace().nth(1).unwrap_or_default();
    if code != "101" {
        return Err(format!("server returned HTTP {code} instead of 101"));
    }
    let mut upgrade = None;
    let mut connection = None;
    let mut accept = None;
    let mut protocol = None;
    let mut extensions = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("upgrade") {
            upgrade = Some(value);
        } else if name.eq_ignore_ascii_case("connection") {
            connection = Some(value);
        } else if name.eq_ignore_ascii_case("sec-websocket-accept") {
            accept = Some(value);
        } else if name.eq_ignore_ascii_case("sec-websocket-protocol") {
            protocol = Some(value);
        } else if name.eq_ignore_ascii_case("sec-websocket-extensions") {
            extensions = Some(value);
        }
    }
    if !upgrade.is_some_and(|value| value.eq_ignore_ascii_case("websocket")) {
        return Err("upgrade response is missing Upgrade: websocket".to_owned());
    }
    if !connection.is_some_and(|text| {
        text.split(',')
            .any(|part| part.trim().eq_ignore_ascii_case("upgrade"))
    }) {
        return Err("upgrade response is missing Connection: Upgrade".to_owned());
    }
    if accept != Some(derive_accept_key(key.as_bytes()).as_str()) {
        return Err("upgrade response carries the wrong Sec-WebSocket-Accept".to_owned());
    }
    if extensions.is_some_and(|text| !text.is_empty()) {
        return Err("server enabled a websocket extension that was not offered".to_owned());
    }
    match protocol.filter(|part| !part.is_empty()) {
        None => Ok(None),
        Some(part)
            if part == SUBPROTOCOL_V3
                || part == SUBPROTOCOL_V4_NATIVE
                || part == SUBPROTOCOL_V5 =>
        {
            Ok(Some(part.to_owned()))
        }
        Some(part) => Err(format!(
            "server picked a subprotocol that was not offered: {part}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn last_address_gets_full_remaining_connect_budget() {
        assert_eq!(
            address_connect_limit(0, 2, Duration::from_secs(8)),
            PER_ADDRESS_CONNECT_TIMEOUT
        );
        assert_eq!(
            address_connect_limit(1, 2, Duration::from_secs(5)),
            Duration::from_secs(5)
        );
        assert_eq!(
            address_connect_limit(0, 2, Duration::from_secs(2)),
            Duration::from_secs(2)
        );
        assert_eq!(
            address_connect_limit(0, 1, Duration::from_secs(8)),
            Duration::from_secs(8)
        );
    }

    #[tokio::test]
    async fn connect_any_fails_over_from_unreachable_first_address_to_listening_second() {
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("closed listener");
        let closed_addr = closed.local_addr().expect("closed addr");
        drop(closed);

        let listening = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("listening socket");
        let listening_addr = listening.local_addr().expect("listening addr");
        let accept = tokio::spawn(async move { listening.accept().await });

        let stream = connect_any(
            &[closed_addr, listening_addr],
            Instant::now() + Duration::from_secs(8),
        )
        .await
        .expect("should fail over to second address");
        assert_eq!(stream.peer_addr().expect("peer addr"), listening_addr);
        let _ = accept.await;
    }

    #[tokio::test(start_paused = true)]
    async fn connect_any_returns_timeout_when_deadline_already_elapsed() {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 9));
        let error = connect_any(&[addr], Instant::now())
            .await
            .expect_err("expired deadline must time out");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
