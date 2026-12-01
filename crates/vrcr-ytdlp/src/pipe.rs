use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
pub const NOTIFY_TIMEOUT: Duration = Duration::from_millis(1500);
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
#[cfg(windows)]
const CONNECT_POLL: Duration = Duration::from_millis(25);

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
        tokio::time::sleep(CONNECT_POLL.min(deadline - now)).await;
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

pub async fn read_line<R: AsyncRead + Unpin>(stream: &mut R) -> io::Result<Option<String>> {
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

pub async fn send_frame<W: AsyncWrite + Unpin>(stream: &mut W, frame: &[u8]) -> io::Result<()> {
    stream.write_all(frame).await?;
    stream.flush().await
}
