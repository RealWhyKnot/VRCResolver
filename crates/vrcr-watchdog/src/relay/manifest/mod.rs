mod bindings;
mod entities;
mod lines;

use lines::{LineSplitter, read_lines};

pub(crate) use bindings::Binding;
pub use entities::html_decode;

use std::borrow::Cow;
use std::future::Future;
use std::io;
use std::sync::LazyLock;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt};
use regex_lite::{Captures, Regex};
use sha2::{Digest, Sha256};
use url::Url;
use vrcr_shared::base64_url;
use vrcr_shared::first_party::{FirstPartyPolicy, allowed_extension_from_path};

use super::live;

pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
pub const DEFAULT_CONTENT_TYPE: &str = "application/vnd.apple.mpegurl";

const FLUSH_THRESHOLD: usize = 8 * 1024;

static ABSOLUTE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)https?://[^\s"'<>]+"#).unwrap_or_else(|error| panic!("{error}"))
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LocalizeResult {
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub changed: bool,
    pub exceeded: bool,
    pub media: Option<live::MediaInformation>,
    pub kind: PlaylistKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaylistKind {
    #[default]
    Unknown,
    Master,
    Media,
}

impl LocalizeResult {
    pub fn shape(&self) -> String {
        let kind = match self.kind {
            PlaylistKind::Unknown => "unknown",
            PlaylistKind::Master => "master",
            PlaylistKind::Media => "media",
        };
        let media = self.media.unwrap_or_default();
        let mode = if self.kind != PlaylistKind::Media {
            "unknown"
        } else if media.live {
            "live"
        } else {
            "vod"
        };
        format!(
            "kind={kind} mode={mode} segments={} target_ms={} bytes_in={} bytes_out={} trimmed={} kept={}",
            media.segments,
            media.target_ms,
            self.bytes_in,
            self.bytes_out,
            media.kept < media.segments,
            media.kept
        )
    }
}

pub trait ManifestSink {
    fn write(&mut self, chunk: Bytes) -> impl Future<Output = io::Result<()>> + Send;
}

impl ManifestSink for Vec<u8> {
    async fn write(&mut self, chunk: Bytes) -> io::Result<()> {
        self.extend_from_slice(&chunk);
        Ok(())
    }
}

pub fn is_likely_manifest(local_path: &str, target_url: &str, content_type: Option<&str>) -> bool {
    if has_manifest_extension(local_path) || looks_like_manifest_path(local_path) {
        return true;
    }
    if let Ok(url) = Url::parse(target_url)
        && (has_manifest_extension(url.path()) || looks_like_manifest_path(url.path()))
    {
        return true;
    }
    let media = content_type
        .and_then(|text| text.split(';').next())
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase();
    media.contains("mpegurl")
        || media.contains("dash+xml")
        || media == "application/xml"
        || media == "text/xml"
}

pub fn localize(policy: &FirstPartyPolicy, content: &str) -> String {
    let mut output = String::with_capacity(content.len() + 256);
    for (index, line) in read_lines(content).enumerate() {
        if index > 0 {
            output.push('\n');
        }
        output.push_str(&localize_line(policy, line));
    }
    output
}

pub async fn localize_stream<Source, Sink>(
    policy: &FirstPartyPolicy,
    input: Source,
    output: &mut Sink,
    max_bytes: u64,
) -> io::Result<LocalizeResult>
where
    Source: Stream<Item = io::Result<Bytes>> + Unpin,
    Sink: ManifestSink,
{
    localize_stream_with_ending(policy, input, output, max_bytes, b"\n", None).await
}

async fn localize_stream_with_ending<Source, Sink>(
    policy: &FirstPartyPolicy,
    mut input: Source,
    output: &mut Sink,
    max_bytes: u64,
    ending: &[u8],
    binding: Option<Binding<'_>>,
) -> io::Result<LocalizeResult>
where
    Source: Stream<Item = io::Result<Bytes>> + Unpin,
    Sink: ManifestSink,
{
    let mut result = LocalizeResult::default();
    let mut binding = binding.map(bindings::PlaylistBinding::new);
    let mut splitter = LineSplitter::default();
    let mut pending = BytesMut::with_capacity(FLUSH_THRESHOLD * 2);
    let mut ready: Vec<Bytes> = Vec::new();
    let mut first = true;
    let mut done = false;
    let mut media = live::MediaInformation {
        live: true,
        ..Default::default()
    };
    let mut hls = false;
    let mut master = false;
    let mut tail_duration = Duration::ZERO;
    while !done {
        let mut handle_line = |raw: &[u8]| {
            if result.exceeded {
                return;
            }
            result.bytes_in += u64::try_from(raw.len()).expect("length fits the byte counter");
            let text = String::from_utf8_lossy(raw);
            match text.trim().split(':').next().unwrap_or_default() {
                "#EXTM3U" => hls = true,
                "#EXT-X-STREAM-INF" | "#EXT-X-MEDIA" | "#EXT-X-I-FRAME-STREAM-INF" => {
                    master = true;
                }
                "#EXTINF" => {
                    media.segments += 1;
                    if media.segments > 1
                        && let Some(duration) =
                            text.strip_prefix("#EXTINF:").and_then(live::duration)
                    {
                        tail_duration = tail_duration.saturating_add(duration);
                    }
                }
                "#EXT-X-ENDLIST" | "#EXT-X-PLAYLIST-TYPE" => media.live = false,
                "#EXT-X-TARGETDURATION" => {
                    media.target_ms = text
                        .split_once(':')
                        .and_then(|(_, value)| value.parse::<u64>().ok())
                        .and_then(|value| value.checked_mul(1000))
                        .unwrap_or(0);
                }
                _ => {}
            }
            let localized = if let Some(binding) = binding.as_mut().filter(|_| hls) {
                binding.bind_line(policy, &text)
            } else {
                localize_line(policy, &text)
            };
            if matches!(localized, Cow::Owned(_)) {
                result.changed = true;
            }
            if !first {
                pending.extend_from_slice(ending);
                result.bytes_out += u64::try_from(ending.len()).unwrap_or(0);
            }
            first = false;
            pending.extend_from_slice(localized.as_bytes());
            result.bytes_out +=
                u64::try_from(localized.len()).expect("length fits the byte counter");
            if pending.len() >= FLUSH_THRESHOLD {
                ready.push(pending.split().freeze());
            }
            if result.bytes_out > max_bytes {
                result.exceeded = true;
            }
        };
        match input.next().await {
            Some(chunk) => {
                let chunk = chunk?;
                media.bytes = media
                    .bytes
                    .saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
                splitter.push_each(&chunk, &mut handle_line);
            }
            None => {
                splitter.finish_each(&mut handle_line);
                done = true;
            }
        }
        for batch in ready.drain(..) {
            output.write(batch).await?;
        }
        if result.exceeded {
            done = true;
        }
    }
    if !pending.is_empty() {
        output.write(pending.freeze()).await?;
    }
    result.bytes_in = media.bytes;
    result.kind = if !hls {
        PlaylistKind::Unknown
    } else if master {
        PlaylistKind::Master
    } else {
        PlaylistKind::Media
    };
    if hls && !master {
        media.kept = media.segments;
        media.needs_trim = media.segments > 120
            || (media.segments > 12 && tail_duration >= Duration::from_secs(60));
        result.media = Some(media);
    }
    Ok(result)
}

pub async fn localize_relay_stream<Source, Sink>(
    policy: &FirstPartyPolicy,
    input: Source,
    output: &mut Sink,
    max_bytes: u64,
) -> io::Result<LocalizeResult>
where
    Source: Stream<Item = io::Result<Bytes>> + Unpin,
    Sink: ManifestSink,
{
    localize_relay_stream_with_budget(
        policy,
        input,
        output,
        max_bytes,
        Duration::from_secs(1),
        Buffering::Unknown,
        None,
    )
    .await
}

pub(crate) enum Buffering {
    Unknown,
    Live,
    Small,
}

pub(crate) async fn localize_relay_stream_with_budget<Source, Sink>(
    policy: &FirstPartyPolicy,
    mut input: Source,
    output: &mut Sink,
    max_bytes: u64,
    budget: Duration,
    buffering: Buffering,
    binding: Option<Binding<'_>>,
) -> io::Result<LocalizeResult>
where
    Source: Stream<Item = io::Result<Bytes>> + Unpin,
    Sink: ManifestSink,
{
    let mut buffered = BytesMut::new();
    let mut splitter = LineSplitter::default();
    let mut first_line = true;
    let started = tokio::time::Instant::now();
    let mut segments = 0;
    let mut live_header = matches!(buffering, Buffering::Live);
    let stream_directly = matches!(buffering, Buffering::Small);
    loop {
        let deadline = started
            + if segments > 120 {
                budget
            } else {
                budget.min(Duration::from_millis(50))
            };
        let next = if live_header {
            Some(input.next().await)
        } else if tokio::time::Instant::now() >= deadline {
            None
        } else {
            tokio::time::timeout_at(deadline, input.next()).await.ok()
        };
        let chunk = match next {
            Some(Some(Ok(chunk))) => chunk,
            Some(None) => break,
            Some(Some(Err(error))) => {
                let prefix = futures_util::stream::iter([Ok(buffered.freeze()), Err(error)]);
                return localize_stream_with_ending(
                    policy, prefix, output, max_bytes, b"\n", binding,
                )
                .await;
            }
            None => {
                let prefix = futures_util::stream::iter([Ok(buffered.freeze())]);
                return stream_untrimmed(
                    policy,
                    prefix.chain(input),
                    output,
                    max_bytes,
                    "budget",
                    binding,
                )
                .await;
            }
        };
        if buffered.len().saturating_add(chunk.len()) > live::MAX_INPUT_BYTES {
            let prefix = futures_util::stream::iter([Ok(buffered.freeze()), Ok(chunk)]);
            return stream_untrimmed(
                policy,
                prefix.chain(input),
                output,
                max_bytes,
                "size limit",
                binding,
            )
            .await;
        }
        buffered.extend_from_slice(&chunk);
        let mut bypass = false;
        splitter.push_each(&chunk, |raw| {
            if bypass {
                return;
            }
            let line = String::from_utf8_lossy(raw);
            if line.starts_with("#EXTINF:") {
                segments += 1;
            }
            if segments == 0
                && line
                    .strip_prefix("#EXT-X-MEDIA-SEQUENCE:")
                    .and_then(|value| value.trim().parse::<u64>().ok())
                    .is_some_and(|sequence| sequence > 0)
            {
                live_header = true;
            }
            if first_line {
                first_line = false;
                if line.trim() != "#EXTM3U" {
                    bypass = true;
                    return;
                }
            }
            if matches!(
                line.trim().split(':').next().unwrap_or_default(),
                "#EXT-X-ENDLIST"
                    | "#EXT-X-PLAYLIST-TYPE"
                    | "#EXT-X-STREAM-INF"
                    | "#EXT-X-MEDIA"
                    | "#EXT-X-I-FRAME-STREAM-INF"
                    | "#EXT-X-PART"
                    | "#EXT-X-PART-INF"
                    | "#EXT-X-PRELOAD-HINT"
                    | "#EXT-X-RENDITION-REPORT"
                    | "#EXT-X-SKIP"
                    | "#EXT-X-DEFINE"
            ) {
                bypass = true;
            }
        });
        if bypass
            || (stream_directly && !live_header)
            || u64::try_from(buffered.len()).unwrap_or(u64::MAX) > max_bytes
        {
            let prefix = futures_util::stream::iter([Ok(buffered.freeze())]);
            return stream_untrimmed(
                policy,
                prefix.chain(input),
                output,
                max_bytes,
                if bypass {
                    "bypass tag"
                } else if stream_directly && !live_header {
                    "budget"
                } else {
                    "size limit"
                },
                binding,
            )
            .await;
        }
    }
    let bytes_in = u64::try_from(buffered.len()).unwrap_or(u64::MAX);
    let has_crlf = memchr::memchr(b'\r', &buffered)
        .is_some_and(|_| buffered.windows(2).any(|pair| pair == b"\r\n"));
    let (body, media) = match std::str::from_utf8(&buffered) {
        Ok(body) => match live::trim(body) {
            (Cow::Owned(trimmed), media) => (Bytes::from(trimmed.into_bytes()), media),
            (Cow::Borrowed(_), media) => (buffered.freeze(), media),
        },
        Err(_) => (buffered.freeze(), None),
    };
    let trimmed = media.is_some_and(|information| information.kept < information.segments);
    let ending: &[u8] = if trimmed && has_crlf { b"\r\n" } else { b"\n" };
    let mut result = localize_stream_with_ending(
        policy,
        futures_util::stream::iter([Ok(body)]),
        output,
        max_bytes,
        ending,
        binding,
    )
    .await?;
    result.bytes_in = bytes_in;
    result.changed |= trimmed;
    if media.is_some() {
        result.media = media;
    }
    Ok(result)
}

async fn stream_untrimmed<Source, Sink>(
    policy: &FirstPartyPolicy,
    input: Source,
    output: &mut Sink,
    max_bytes: u64,
    reason: &'static str,
    binding: Option<Binding<'_>>,
) -> io::Result<LocalizeResult>
where
    Source: Stream<Item = io::Result<Bytes>> + Unpin,
    Sink: ManifestSink,
{
    let mut result =
        localize_stream_with_ending(policy, input, output, max_bytes, b"\n", binding).await?;
    if let Some(media) = result.media.as_mut() {
        media.untrimmed = reason;
    }
    Ok(result)
}

pub fn localize_line<'line>(policy: &FirstPartyPolicy, line: &'line str) -> Cow<'line, str> {
    if line.trim_start().starts_with("#EXT-X-DEFINE:") {
        return Cow::Borrowed(line);
    }
    let mut localized: Cow<'line, str> = if line.contains("://") {
        rewrite_absolute_urls(policy, line)
    } else {
        Cow::Borrowed(line)
    };
    if !localized.starts_with('#') && !localized.trim().is_empty() {
        let lead = localized.len() - localized.trim_start().len();
        let trimmed = localized.trim();
        if !starts_with_ignore_case(trimmed, "data:")
            && let Some(replacement) = build_local_target(policy, trimmed)
        {
            let tail = lead + trimmed.len();
            let spliced = format!("{}{replacement}{}", &localized[..lead], &localized[tail..]);
            localized = Cow::Owned(spliced);
        }
    }
    localized
}

fn rewrite_absolute_urls<'line>(policy: &FirstPartyPolicy, line: &'line str) -> Cow<'line, str> {
    let mut hit = false;
    let replaced = ABSOLUTE_URL.replace_all(line, |caps: &Captures<'_>| {
        let found = &caps[0];
        match build_local_target(policy, &html_decode(found.trim())) {
            Some(text) => {
                hit = true;
                text
            }
            None => found.to_owned(),
        }
    });
    if hit {
        Cow::Owned(replaced.into_owned())
    } else {
        Cow::Borrowed(line)
    }
}

pub fn build_local_target(policy: &FirstPartyPolicy, original: &str) -> Option<String> {
    let url = Url::parse(original).ok()?;
    if !policy.is_playback_proxy(&url) {
        return None;
    }
    let extension = match allowed_extension_from_path(url.path()) {
        "" => "bin",
        text => text,
    };
    let file = url.path().rsplit('/').next().unwrap_or_default();
    let name = if allowed_extension_from_path(url.path()).is_empty()
        && !file.to_ascii_lowercase().ends_with(".bin")
    {
        format!("proxy.{extension}")
    } else {
        file.to_owned()
    };
    let normalized = url.to_string();
    Some(format!(
        "proxy/{}/{name}?target={}",
        target_namespace(&normalized),
        base64_url::encode(&normalized)
    ))
}

pub fn target_namespace(normalized: &str) -> String {
    let hash = Sha256::digest(normalized.as_bytes());
    hex::encode(&hash[..8])
}

fn has_manifest_extension(path: &str) -> bool {
    matches!(allowed_extension_from_path(path), "m3u8" | "mpd")
}

fn looks_like_manifest_path(path: &str) -> bool {
    let file = path.rsplit(['/', '\\']).next().unwrap_or_default();
    if file.eq_ignore_ascii_case("manifest") {
        return true;
    }
    starts_with_ignore_case(file, "manifest.") && has_manifest_extension(file)
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.is_char_boundary(prefix.len())
        && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}
