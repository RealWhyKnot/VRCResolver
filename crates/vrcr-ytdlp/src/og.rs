use std::future::Future;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

pub const TIMEOUT_EXIT_CODE: i32 = 1;
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(5);
const MAX_STDOUT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_STDERR_BYTES: u64 = 1024 * 1024;

const CONTENT_GONE: [&str; 9] = [
    "Video unavailable",
    "This video is no longer available",
    "This video is not available",
    "removed by the uploader",
    "closed their YouTube account",
    "account associated",
    "Private video",
    "HTTP Error 404",
    "HTTP Error 410",
];

pub fn classify_failure(stderr: &str) -> &'static str {
    if stderr.is_empty() {
        return "unknown";
    }
    let lower = stderr.to_lowercase();
    let has = |needle: &str| lower.contains(&needle.to_lowercase());
    if has("HTTP Error 403") {
        "cf_403"
    } else if has("HTTP Error 429") {
        "rate_limited"
    } else if has("Sign in to confirm") || has("Sign in to verify") {
        "sign_in_required"
    } else if CONTENT_GONE.iter().any(|name| has(name)) {
        "content_not_found"
    } else {
        "unknown"
    }
}

pub struct OgRun {
    pub exit: i32,
    pub timed_out: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub async fn run(
    og_path: &Path,
    arguments: &[String],
    working_dir: &Path,
    budget: Duration,
) -> std::io::Result<OgRun> {
    let mut command = Command::new(og_path);
    command
        .args(arguments)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let result = collect_output(stdout, stderr, child.wait(), budget).await;
    if result.as_ref().map_or(true, |output| output.timed_out) {
        kill_tree(&mut child).await;
    }
    result
}

#[derive(Clone, Copy)]
enum LimitMode {
    Reject,
    Truncate,
}

async fn read_into(
    reader: Option<impl AsyncRead + Unpin>,
    limit: u64,
    buffer: &std::sync::Mutex<Vec<u8>>,
    mode: LimitMode,
) -> io::Result<()> {
    let Some(mut reader) = reader else {
        return Ok(());
    };
    let mut chunk = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let count = match mode {
            LimitMode::Truncate => reader.read(&mut chunk).await?,
            LimitMode::Reject => {
                let remaining = (limit + 1).saturating_sub(total);
                let step = usize::try_from(remaining)
                    .unwrap_or(chunk.len())
                    .min(chunk.len());
                reader.read(&mut chunk[..step]).await?
            }
        };
        if count == 0 {
            return Ok(());
        }
        match mode {
            LimitMode::Truncate => {
                let allowed = usize::try_from(limit.saturating_sub(total)).unwrap_or(usize::MAX);
                let keep = count.min(allowed);
                if keep > 0 {
                    buffer
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .extend_from_slice(&chunk[..keep]);
                }
                total = total.saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
            }
            LimitMode::Reject => {
                total = total.saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
                if total > limit {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "yt-dlp output exceeds the size limit",
                    ));
                }
                buffer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .extend_from_slice(&chunk[..count]);
            }
        }
    }
}

#[cfg(test)]
async fn read_output(reader: Option<impl AsyncRead + Unpin>, limit: u64) -> io::Result<Vec<u8>> {
    let buffer = std::sync::Mutex::new(Vec::new());
    read_into(reader, limit, &buffer, LimitMode::Reject).await?;
    Ok(buffer
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner()))
}

async fn collect_output(
    stdout: Option<impl AsyncRead + Unpin>,
    stderr: Option<impl AsyncRead + Unpin>,
    wait: impl Future<Output = io::Result<ExitStatus>>,
    budget: Duration,
) -> io::Result<OgRun> {
    let stdout_buffer = std::sync::Mutex::new(Vec::new());
    let stderr_buffer = std::sync::Mutex::new(Vec::new());
    let (exit_status, drained) = {
        let readers = async {
            tokio::try_join!(
                read_into(stdout, MAX_STDOUT_BYTES, &stdout_buffer, LimitMode::Reject),
                read_into(
                    stderr,
                    MAX_STDERR_BYTES,
                    &stderr_buffer,
                    LimitMode::Truncate
                ),
            )
        };
        let wait = tokio::time::timeout(budget, wait);
        tokio::pin!(readers, wait);
        let mut drained = false;
        let status = tokio::select! {
            status = &mut wait => status,
            output = &mut readers => {
                output?;
                drained = true;
                wait.await
            }
        };
        match status {
            Ok(status) => {
                let status = status?;
                if !drained
                    && let Ok(output) = tokio::time::timeout(DRAIN_AFTER_EXIT, readers).await
                {
                    output?;
                    drained = true;
                }
                (Some(status), drained)
            }
            Err(_) => (None, drained),
        }
    };
    match exit_status {
        Some(status) => {
            let mut stdout = stdout_buffer
                .into_inner()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !drained && !stdout.ends_with(b"\n") {
                stdout.clear();
            }
            Ok(OgRun {
                exit: status.code().unwrap_or(-1),
                timed_out: false,
                stdout,
                stderr: stderr_buffer
                    .into_inner()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            })
        }
        None => Ok(OgRun {
            exit: TIMEOUT_EXIT_CODE,
            timed_out: true,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
    }
}

async fn kill_tree(child: &mut tokio::process::Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut taskkill = Command::new("taskkill");
        taskkill
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .creation_flags(CREATE_NO_WINDOW);
        let _ = tokio::time::timeout(Duration::from_secs(5), taskkill.status()).await;
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

#[cfg(test)]
mod tests {
    use std::future::{pending, ready};
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll};
    use tokio::io::ReadBuf;

    use super::*;

    struct HeldReader(Arc<AtomicUsize>);

    impl AsyncRead for HeldReader {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Pending
        }
    }

    impl Drop for HeldReader {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn success() -> ExitStatus {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(0)
    }

    #[tokio::test]
    async fn oversized_output_is_rejected_without_reading_the_rest() {
        let mut source: &[u8] = b"123456789";
        let result = read_output(Some(&mut source), 4).await;
        assert_eq!(
            result.expect_err("oversized output must fail").kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(source, b"6789");
        assert_eq!(
            read_output(Some(&b"1234"[..]), 4)
                .await
                .expect("exact limit is allowed"),
            b"1234"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn drain_timeout_drops_both_pipe_readers() {
        let closed = Arc::new(AtomicUsize::new(0));
        let output = collect_output(
            Some(HeldReader(Arc::clone(&closed))),
            Some(HeldReader(Arc::clone(&closed))),
            ready(Ok(success())),
            Duration::from_secs(30),
        )
        .await
        .expect("the child exited successfully");
        assert_eq!(output.exit, 0);
        assert_eq!(closed.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn process_timeout_drops_both_pipe_readers() {
        let closed = Arc::new(AtomicUsize::new(0));
        let output = collect_output(
            Some(HeldReader(Arc::clone(&closed))),
            Some(HeldReader(Arc::clone(&closed))),
            pending(),
            Duration::from_secs(30),
        )
        .await
        .expect("timeout is reported in the result");
        assert!(output.timed_out);
        assert_eq!(closed.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_capture_drops_both_pipe_readers() {
        let closed = Arc::new(AtomicUsize::new(0));
        let capture = collect_output(
            Some(HeldReader(Arc::clone(&closed))),
            Some(HeldReader(Arc::clone(&closed))),
            pending(),
            Duration::from_secs(30),
        );
        {
            tokio::pin!(capture);
            tokio::select! {
                biased;
                _ = &mut capture => panic!("capture must remain pending"),
                () = ready(()) => {}
            }
        }
        assert_eq!(closed.load(Ordering::SeqCst), 2);
    }

    struct PartialThenHeld {
        payload: Vec<u8>,
        offset: usize,
        closed: Arc<AtomicUsize>,
    }

    impl AsyncRead for PartialThenHeld {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.offset < self.payload.len() {
                let remaining = &self.payload[self.offset..];
                let count = remaining.len().min(buffer.remaining());
                buffer.put_slice(&remaining[..count]);
                self.offset += count;
                return Poll::Ready(Ok(()));
            }
            Poll::Pending
        }
    }

    impl Drop for PartialThenHeld {
        fn drop(&mut self) {
            self.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn drain_timeout_preserves_already_read_stdout_and_stderr() {
        let closed = Arc::new(AtomicUsize::new(0));
        let output = collect_output(
            Some(PartialThenHeld {
                payload: b"https://cdn.example/video.mp4\n".to_vec(),
                offset: 0,
                closed: Arc::clone(&closed),
            }),
            Some(PartialThenHeld {
                payload: b"warning: noisy stderr\n".to_vec(),
                offset: 0,
                closed: Arc::clone(&closed),
            }),
            ready(Ok(success())),
            Duration::from_secs(30),
        )
        .await
        .expect("the child exited successfully");
        assert_eq!(output.exit, 0);
        assert!(!output.timed_out);
        assert_eq!(output.stdout, b"https://cdn.example/video.mp4\n");
        assert_eq!(output.stderr, b"warning: noisy stderr\n");
        assert_eq!(closed.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn drain_timeout_discards_incomplete_stdout_line() {
        let closed = Arc::new(AtomicUsize::new(0));
        let output = collect_output(
            Some(PartialThenHeld {
                payload: b"https://cdn.example/vid".to_vec(),
                offset: 0,
                closed: Arc::clone(&closed),
            }),
            Some(HeldReader(Arc::clone(&closed))),
            ready(Ok(success())),
            Duration::from_secs(30),
        )
        .await
        .expect("the child exited successfully");
        assert_eq!(output.exit, 0);
        assert!(!output.timed_out);
        assert_eq!(output.stdout, b"");
        assert_eq!(closed.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn oversized_stderr_is_truncated_without_losing_stdout() {
        let limit = usize::try_from(MAX_STDERR_BYTES).expect("stderr limit fits usize");
        let noisy = vec![b'e'; limit + 4096];
        let output = collect_output(
            Some(&b"https://cdn.example/video.mp4\n"[..]),
            Some(noisy.as_slice()),
            ready(Ok(success())),
            Duration::from_secs(30),
        )
        .await
        .expect("oversized stderr must not lose stdout");
        assert_eq!(output.exit, 0);
        assert_eq!(output.stdout, b"https://cdn.example/video.mp4\n");
        assert_eq!(output.stderr.len(), limit);
    }
}
