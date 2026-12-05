use std::convert::Infallible;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::{
    ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HeaderValue, RANGE,
};
use http::{Method, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::report::HttpTelemetrySnapshot;

type ResponseBody = BoxBody<Bytes, io::Error>;

const CHUNK_SIZE: usize = 32 * 1024;
const MAX_RECORDED_PATHS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeMode {
    Seekable,
    Unseekable,
}

struct ServerState {
    root_directory: PathBuf,
    telemetry: Mutex<HttpTelemetrySnapshot>,
    shutdown: CancellationToken,
    tasks: TaskTracker,
}

pub struct FixtureServer {
    state: Arc<ServerState>,
    local_address: SocketAddr,
}

impl FixtureServer {
    pub async fn start(root_directory: PathBuf) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let local_address = listener.local_addr()?;
        let state = Arc::new(ServerState {
            root_directory,
            telemetry: Mutex::new(HttpTelemetrySnapshot::default()),
            shutdown: CancellationToken::new(),
            tasks: TaskTracker::new(),
        });
        let accept_state = Arc::clone(&state);
        state.tasks.spawn(accept_loop(accept_state, listener));
        Ok(Self {
            state,
            local_address,
        })
    }

    pub fn port(&self) -> u16 {
        self.local_address.port()
    }

    pub fn local_address(&self) -> SocketAddr {
        self.local_address
    }

    pub fn url(&self, mode: ServeMode, relative_path: &str) -> String {
        let prefix = match mode {
            ServeMode::Seekable => "seekable",
            ServeMode::Unseekable => "unseekable",
        };
        let trimmed = relative_path.trim_start_matches('/');
        format!("http://127.0.0.1:{}/{prefix}/{trimmed}", self.port())
    }

    pub fn proxy_url(&self, host: &str, mode: ServeMode, relative_path: &str) -> String {
        let prefix = match mode {
            ServeMode::Seekable => "seekable",
            ServeMode::Unseekable => "unseekable",
        };
        let trimmed = relative_path.trim_start_matches('/');
        format!("http://{host}:{}/api/proxy/{prefix}/{trimmed}", self.port())
    }

    pub fn reset_telemetry(&self) {
        let mut telemetry = self
            .state
            .telemetry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *telemetry = HttpTelemetrySnapshot::default();
    }

    pub fn telemetry(&self) -> HttpTelemetrySnapshot {
        self.state
            .telemetry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub async fn stop(self) {
        self.state.shutdown.cancel();
        self.state.tasks.close();
        self.state.tasks.wait().await;
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.state.shutdown.cancel();
    }
}

async fn accept_loop(state: Arc<ServerState>, listener: TcpListener) {
    loop {
        let accepted = tokio::select! {
            () = state.shutdown.cancelled() => return,
            result = listener.accept() => result,
        };
        if let Ok((stream, _)) = accepted {
            let _ = stream.set_nodelay(true);
            let connection_state = Arc::clone(&state);
            state
                .tasks
                .spawn(serve_connection(connection_state, stream));
        }
    }
}

async fn serve_connection(state: Arc<ServerState>, stream: TcpStream) {
    let service_state = Arc::clone(&state);
    let service = service_fn(move |request: Request<Incoming>| {
        let request_state = Arc::clone(&service_state);
        async move { Ok::<_, Infallible>(handle_request(&request_state, &request).await) }
    });
    let connection = http1::Builder::new()
        .keep_alive(true)
        .serve_connection(TokioIo::new(stream), service);
    tokio::select! {
        () = state.shutdown.cancelled() => {}
        _ = connection => {}
    }
}

async fn handle_request(
    state: &ServerState,
    request: &Request<Incoming>,
) -> Response<ResponseBody> {
    let method = request.method();
    if method != Method::GET && method != Method::HEAD {
        return empty_response(StatusCode::METHOD_NOT_ALLOWED);
    }

    let request_path = request.uri().path();
    let has_range = request.headers().contains_key(RANGE);
    record_request(state, method, request_path, has_range);

    let Some((mode, relative_path)) = parse_route(request_path) else {
        return empty_response(StatusCode::NOT_FOUND);
    };
    let Some(file_path) = resolve_safe_path(&state.root_directory, relative_path) else {
        return empty_response(StatusCode::BAD_REQUEST);
    };
    let content_type = content_type_for(&file_path);
    let Ok(Ok(bytes)) = tokio::task::spawn_blocking(move || std::fs::read(&file_path)).await else {
        return empty_response(StatusCode::NOT_FOUND);
    };

    match mode {
        ServeMode::Seekable => serve_seekable(state, request, &bytes, content_type),
        ServeMode::Unseekable => serve_unseekable(method, &bytes, content_type),
    }
}

fn serve_seekable(
    state: &ServerState,
    request: &Request<Incoming>,
    bytes: &[u8],
    content_type: &'static str,
) -> Response<ResponseBody> {
    let total = bytes.len();
    let is_head = request.method() == Method::HEAD;

    if let Some(range_header) = request
        .headers()
        .get(RANGE)
        .and_then(|value| value.to_str().ok())
    {
        let Some((start, end)) = parse_byte_range(range_header, total) else {
            let mut response = empty_response(StatusCode::RANGE_NOT_SATISFIABLE);
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
                response.headers_mut().insert(CONTENT_RANGE, value);
            }
            return response;
        };
        record_partial_content(state);
        let slice_length = end - start + 1;
        let body = if is_head {
            Empty::new().map_err(infallible_to_io).boxed()
        } else {
            Full::new(Bytes::copy_from_slice(&bytes[start..=end]))
                .map_err(infallible_to_io)
                .boxed()
        };
        let mut response = Response::new(body);
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        let headers = response.headers_mut();
        headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
        headers.insert(CONTENT_LENGTH, HeaderValue::from(slice_length));
        if let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
            headers.insert(CONTENT_RANGE, value);
        }
        return response;
    }

    let body = if is_head {
        Empty::new().map_err(infallible_to_io).boxed()
    } else {
        Full::new(Bytes::copy_from_slice(bytes))
            .map_err(infallible_to_io)
            .boxed()
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(total));
    response
}

fn serve_unseekable(
    method: &Method,
    bytes: &[u8],
    content_type: &'static str,
) -> Response<ResponseBody> {
    let body = if method == Method::HEAD {
        BodyExt::boxed(StreamBody::new(futures_util::stream::empty::<
            io::Result<Frame<Bytes>>,
        >()))
    } else {
        let chunks: Vec<io::Result<Frame<Bytes>>> = bytes
            .chunks(CHUNK_SIZE)
            .map(|slice| Ok(Frame::data(Bytes::copy_from_slice(slice))))
            .collect();
        BodyExt::boxed(StreamBody::new(futures_util::stream::iter(chunks)))
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

fn record_request(state: &ServerState, method: &Method, path: &str, has_range: bool) {
    let mut telemetry = state
        .telemetry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    telemetry.total_requests += 1;
    if method == Method::HEAD {
        telemetry.head_requests += 1;
    }
    if has_range {
        telemetry.range_requests += 1;
    }
    if telemetry.recorded_paths.len() < MAX_RECORDED_PATHS {
        telemetry.recorded_paths.push(format!("{method} {path}"));
    }
    drop(telemetry);
}

fn record_partial_content(state: &ServerState) {
    let mut telemetry = state
        .telemetry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    telemetry.partial_content_responses += 1;
}

fn parse_route(path: &str) -> Option<(ServeMode, &str)> {
    let normalized = path.strip_prefix("/api/proxy").unwrap_or(path);
    if let Some(rest) = normalized.strip_prefix("/seekable/") {
        return Some((ServeMode::Seekable, rest));
    }
    if let Some(rest) = normalized.strip_prefix("/unseekable/") {
        return Some((ServeMode::Unseekable, rest));
    }
    None
}

fn resolve_safe_path(root_directory: &Path, relative_path: &str) -> Option<PathBuf> {
    if relative_path.is_empty() {
        return None;
    }
    let mut resolved = root_directory.to_path_buf();
    for component in Path::new(relative_path).components() {
        match component {
            Component::Normal(part) => resolved.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(resolved)
}

fn content_type_for(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("mp4" | "m4s") => "video/mp4",
        Some("m3u8") => "application/vnd.apple.mpegurl",
        Some("ts") => "video/mp2t",
        Some("aac") => "audio/aac",
        _ => "application/octet-stream",
    }
}

pub fn parse_byte_range(header: &str, total: usize) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let specification = header.trim().strip_prefix("bytes=")?;
    let first_range = specification.split(',').next()?.trim();
    let (start_text, end_text) = first_range.split_once('-')?;
    if start_text.is_empty() {
        let suffix: usize = end_text.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: usize = start_text.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_text.is_empty() {
        total - 1
    } else {
        let parsed: usize = end_text.parse().ok()?;
        if parsed < start {
            return None;
        }
        parsed.min(total - 1)
    };
    Some((start, end))
}

fn empty_response(status: StatusCode) -> Response<ResponseBody> {
    let mut response = Response::new(Empty::new().map_err(infallible_to_io).boxed());
    *response.status_mut() = status;
    response
}

fn infallible_to_io(never: Infallible) -> io::Error {
    match never {}
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[test]
    fn byte_range_parser_handles_closed_open_suffix_and_invalid_ranges() {
        assert_eq!(parse_byte_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_byte_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_byte_range("bytes=900-5000", 1000), Some((900, 999)));
        assert_eq!(parse_byte_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_byte_range("bytes=-2000", 1000), Some((0, 999)));
        assert_eq!(parse_byte_range("bytes=1000-1001", 1000), None);
        assert_eq!(parse_byte_range("bytes=20-10", 1000), None);
        assert_eq!(parse_byte_range("bytes=-0", 1000), None);
        assert_eq!(parse_byte_range("items=0-10", 1000), None);
        assert_eq!(parse_byte_range("bytes=0-1", 0), None);
    }

    async fn send_raw_request(port: u16, request: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap_or_else(|error| panic!("connect failed: {error}"));
        stream
            .write_all(request.as_bytes())
            .await
            .unwrap_or_else(|error| panic!("write failed: {error}"));
        let mut buffer = Vec::new();
        let _ = stream.read_to_end(&mut buffer).await;
        String::from_utf8_lossy(&buffer).into_owned()
    }

    #[tokio::test]
    async fn fixture_server_distinguishes_seekable_range_and_unseekable_chunked_modes() {
        let directory = tempfile::TempDir::new().unwrap_or_else(|error| panic!("{error}"));
        std::fs::write(directory.path().join("sample.mp4"), b"0123456789abcdef")
            .unwrap_or_else(|error| panic!("{error}"));
        let server = FixtureServer::start(directory.path().to_path_buf())
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let partial = send_raw_request(
            server.port(),
            "GET /seekable/sample.mp4 HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=4-7\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(partial.starts_with("HTTP/1.1 206"), "{partial}");
        assert!(partial.contains("accept-ranges: bytes"), "{partial}");
        assert!(partial.contains("content-range: bytes 4-7/16"), "{partial}");
        assert!(partial.ends_with("\r\n\r\n4567"), "{partial}");
        let snapshot = server.telemetry();
        assert_eq!(snapshot.range_requests, 1);
        assert_eq!(snapshot.partial_content_responses, 1);

        server.reset_telemetry();
        let chunked = send_raw_request(
            server.port(),
            "GET /unseekable/sample.mp4 HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=4-7\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(chunked.starts_with("HTTP/1.1 200"), "{chunked}");
        assert!(chunked.contains("accept-ranges: none"), "{chunked}");
        assert!(chunked.contains("transfer-encoding: chunked"), "{chunked}");
        assert!(!chunked.contains("content-length:"), "{chunked}");
        assert_eq!(server.telemetry().partial_content_responses, 0);

        let head_unseekable = send_raw_request(
            server.port(),
            "HEAD /unseekable/sample.mp4 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(
            head_unseekable.starts_with("HTTP/1.1 200"),
            "{head_unseekable}"
        );
        assert!(
            head_unseekable.contains("accept-ranges: none"),
            "{head_unseekable}"
        );
        assert!(
            !head_unseekable.contains("content-length:"),
            "{head_unseekable}"
        );

        let proxy_partial = send_raw_request(
            server.port(),
            "GET /api/proxy/seekable/sample.mp4 HTTP/1.1\r\nHost: fixture.vrcresolver.com\r\nRange: bytes=0-3\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(proxy_partial.starts_with("HTTP/1.1 206"), "{proxy_partial}");
        assert!(proxy_partial.ends_with("\r\n\r\n0123"), "{proxy_partial}");

        server.stop().await;
    }
}
