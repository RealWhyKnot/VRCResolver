use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use url::Url;
use vrcr_shared::logutil;
use vrcr_shared::wire::{Player, ResolveRequest, ResolveResponse, action};

pub const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
pub const MARKER_HOST: &str = "localhost.youtube.com";
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: Option<String>,
    pub truncated: bool,
}

pub async fn read_line<Pipe: AsyncRead + Unpin>(text: &mut Pipe) -> std::io::Result<Line> {
    let mut output = Vec::new();
    let mut buffer = [0u8; 4096];
    let mut saw_newline = false;
    let mut total_read = 0usize;
    while total_read < MAX_REQUEST_BYTES {
        let count = text.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        let chunk = &buffer[..count];
        let consume = match chunk.iter().position(|byte| *byte == b'\n') {
            Some(index) => {
                saw_newline = true;
                index
            }
            None => count,
        };
        for byte in &chunk[..consume] {
            if total_read >= MAX_REQUEST_BYTES {
                break;
            }
            total_read += 1;
            if *byte != b'\r' {
                output.push(*byte);
            }
        }
        if saw_newline {
            break;
        }
    }
    let truncated = !saw_newline && total_read >= MAX_REQUEST_BYTES;
    if output.is_empty() && !truncated {
        return Ok(Line {
            text: None,
            truncated: false,
        });
    }
    Ok(Line {
        truncated,
        text: (!output.is_empty()).then(|| String::from_utf8_lossy(&output).into_owned()),
    })
}

pub async fn write_frame<Pipe: AsyncWrite + Unpin>(
    text: &mut Pipe,
    frame: &[u8],
) -> std::io::Result<()> {
    let mut payload = Vec::with_capacity(frame.len() + 1);
    payload.extend_from_slice(frame);
    payload.push(b'\n');
    match tokio::time::timeout(WRITE_TIMEOUT, async {
        text.write_all(&payload).await?;
        text.flush().await
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

pub fn fallback_frame(id: &str, reason: &str) -> Vec<u8> {
    let frame = ResolveResponse {
        action: action::FALLBACK_NATIVE.to_owned(),
        id: id.to_owned(),
        reason: Some(reason.to_owned()),
        ..ResolveResponse::default()
    };
    serde_json::to_vec(&frame).unwrap_or_default()
}

pub async fn write_fallback<Pipe: AsyncWrite + Unpin>(text: &mut Pipe, id: &str, reason: &str) {
    let _ = write_frame(text, &fallback_frame(id, reason)).await;
}

pub fn is_localhost_youtube_url(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|url| {
            url.host_str()
                .map(|host| host.eq_ignore_ascii_case(MARKER_HOST))
        })
        .unwrap_or(false)
}

pub fn player_label(request: &ResolveRequest) -> String {
    let player = if request.player == Some(Player::Unity) {
        "Unity"
    } else {
        "AVPro"
    };
    if let Some(height) = request.max_height.filter(|height| *height > 0) {
        return format!("{player} {height}p");
    }
    if let Some(cap) = request
        .vrchat_format_arg
        .as_deref()
        .and_then(first_height_cap)
    {
        return format!("{player} {cap}p");
    }
    format!("{player} max")
}

fn first_height_cap(format_argument: &str) -> Option<&str> {
    let mut rest = format_argument;
    while let Some(index) = rest.find("height<=") {
        let after = &rest[index + "height<=".len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            return Some(&after[..digits]);
        }
        rest = after;
    }
    None
}

pub fn correlation_id_suffix(correlation_id: Option<&str>) -> String {
    match correlation_id {
        Some(text) if !text.is_empty() => {
            format!(" cid={}", logutil::sanitize_for_console(text, 64))
        }
        _ => String::new(),
    }
}

#[derive(Deserialize)]
struct FrameAction {
    #[serde(default)]
    action: String,
}

pub fn looks_like_wrapper_event(line: &str) -> bool {
    serde_json::from_str::<FrameAction>(line).is_ok_and(|frame| {
        matches!(
            frame.action.as_str(),
            action::OG_FALLBACK_NOTIFY | action::WRAPPER_OG_FAILED
        )
    })
}
