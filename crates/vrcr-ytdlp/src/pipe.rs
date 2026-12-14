use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use vrcr_shared::wire::{self, TcpIpcEndpoint};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
pub const NOTIFY_TIMEOUT: Duration = Duration::from_millis(1500);
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
#[cfg(windows)]
const CONNECT_POLL_INITIAL: Duration = Duration::from_millis(2);
#[cfg(windows)]
const CONNECT_POLL_MAX: Duration = Duration::from_millis(25);

#[derive(Debug)]
pub enum ConnectError {
    TimedOut,
    NotFound,
    Other(io::Error),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut => formatter.write_str("timed out"),
            Self::NotFound => formatter.write_str("not found"),
            Self::Other(error) => write!(formatter, "{:?}: {error}", error.kind()),
        }
    }
}

pub fn full_name(pipe_name: &str) -> String {
    format!(r"\\.\pipe\{pipe_name}")
}

#[cfg(windows)]
pub type PipeStream = tokio::net::windows::named_pipe::NamedPipeClient;

#[cfg(windows)]
pub async fn connect(pipe_name: &str, timeout: Duration) -> Result<PipeStream, ConnectError> {
    use std::time::Instant;
    use tokio::net::windows::named_pipe::ClientOptions;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;
    let name = full_name(pipe_name);
    let deadline = Instant::now() + timeout;
    let mut poll_delay = CONNECT_POLL_INITIAL;
    loop {
        match ClientOptions::new().open(&name) {
            Ok(client) => return Ok(client),
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {}
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) =>
            {
                return Err(ConnectError::NotFound);
            }
            Err(error) => return Err(ConnectError::Other(error)),
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(ConnectError::TimedOut);
        }
        tokio::time::sleep(poll_delay.min(deadline - now)).await;
        poll_delay = poll_delay.saturating_mul(2).min(CONNECT_POLL_MAX);
    }
}

#[cfg(not(windows))]
pub type PipeStream = tokio::net::UnixStream;

#[cfg(not(windows))]
pub async fn connect(pipe_name: &str, timeout: Duration) -> Result<PipeStream, ConnectError> {
    let path = std::env::temp_dir().join(pipe_name);
    match tokio::time::timeout(timeout, tokio::net::UnixStream::connect(&path)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(error))
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Err(ConnectError::NotFound)
        }
        Ok(Err(error)) => Err(ConnectError::Other(error)),
        Err(_) => Err(ConnectError::TimedOut),
    }
}

pub enum IpcStream {
    Pipe(PipeStream),
    Tcp(TcpStream),
}

impl AsyncRead for IpcStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Pipe(stream) => Pin::new(stream).poll_read(context, buffer),
            Self::Tcp(stream) => Pin::new(stream).poll_read(context, buffer),
        }
    }
}

impl AsyncWrite for IpcStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut *self {
            Self::Pipe(stream) => Pin::new(stream).poll_write(context, buffer),
            Self::Tcp(stream) => Pin::new(stream).poll_write(context, buffer),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Pipe(stream) => Pin::new(stream).poll_flush(context),
            Self::Tcp(stream) => Pin::new(stream).poll_flush(context),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Pipe(stream) => Pin::new(stream).poll_shutdown(context),
            Self::Tcp(stream) => Pin::new(stream).poll_shutdown(context),
        }
    }
}

pub fn collect_endpoint_dirs(candidates: &[Option<&std::path::Path>]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for candidate in candidates.iter().flatten() {
        if !candidate.as_os_str().is_empty() && !dirs.iter().any(|existing| existing == candidate) {
            dirs.push((*candidate).to_path_buf());
        }
    }
    dirs
}

pub async fn connect_with_tcp_fallback(
    pipe_name: &str,
    endpoint_dirs: &[PathBuf],
    timeout: Duration,
) -> Result<IpcStream, ConnectError> {
    match connect(pipe_name, timeout).await {
        Ok(stream) => Ok(IpcStream::Pipe(stream)),
        Err(ConnectError::NotFound) => {
            for directory in endpoint_dirs {
                if directory.as_os_str().is_empty() {
                    continue;
                }
                let path = directory.join(wire::IPC_TCP_FILE);
                let Some(endpoint) = wire::read_tcp_endpoint(&path) else {
                    continue;
                };
                if let Ok(stream) = connect_tcp(&endpoint, timeout).await {
                    return Ok(IpcStream::Tcp(stream));
                }
            }
            Err(ConnectError::NotFound)
        }
        Err(error) => Err(error),
    }
}

async fn connect_tcp(
    endpoint: &TcpIpcEndpoint,
    timeout: Duration,
) -> Result<TcpStream, ConnectError> {
    let address = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, endpoint.port));
    let mut stream = match tokio::time::timeout(timeout, TcpStream::connect(address)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionRefused => {
            return Err(ConnectError::NotFound);
        }
        Ok(Err(error)) => return Err(ConnectError::Other(error)),
        Err(_) => return Err(ConnectError::TimedOut),
    };
    let handshake_line = format!("{}{}\n", wire::IPC_TCP_TOKEN_PREFIX, endpoint.token);
    match tokio::time::timeout(timeout, send_frame(&mut stream, handshake_line.as_bytes())).await {
        Ok(Ok(())) => Ok(stream),
        Ok(Err(error)) => Err(ConnectError::Other(error)),
        Err(_) => Err(ConnectError::TimedOut),
    }
}

pub async fn read_line<Reader: AsyncRead + Unpin>(
    stream: &mut Reader,
) -> io::Result<Option<String>> {
    let mut output = Vec::new();
    let mut buffer = [0u8; 4096];
    while output.len() < MAX_RESPONSE_BYTES {
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        let newline = buffer[..count].iter().position(|byte| *byte == b'\n');
        let take = newline.unwrap_or(count);
        for &byte in &buffer[..take] {
            if output.len() >= MAX_RESPONSE_BYTES {
                break;
            }
            if byte != b'\r' {
                output.push(byte);
            }
        }
        if newline.is_some() {
            break;
        }
    }
    Ok((!output.is_empty()).then(|| String::from_utf8_lossy(&output).into_owned()))
}

pub async fn send_frame<Writer: AsyncWrite + Unpin>(
    stream: &mut Writer,
    frame: &[u8],
) -> io::Result<()> {
    stream.write_all(frame).await?;
    stream.flush().await
}
