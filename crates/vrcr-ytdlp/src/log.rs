use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::SystemTime;

use vrcr_shared::logutil::{bare_host, iso8601_utc, sanitize_for_console};

pub const LOG_FILE: &str = "yt-dlp-wrapper.log";
pub const ROTATE_BYTES: u64 = 5 * 1024 * 1024;
pub const MAX_FORMAT_CHARS: usize = 256;
const WITHHELD_FORMAT_MARKERS: [&str; 7] =
    ["://", "token", "cookie", "auth", "passw", "secret", "sig="];

pub struct ShimLog {
    path: Option<PathBuf>,
    rid: String,
    writer: Option<File>,
    failed: bool,
}

impl ShimLog {
    pub fn new(path: Option<PathBuf>, rid: String) -> Self {
        Self {
            path,
            rid,
            writer: None,
            failed: false,
        }
    }

    pub fn rid(&self) -> &str {
        &self.rid
    }

    pub fn line(&mut self, message: &str) {
        let message = sanitize_for_console(message, usize::MAX);
        let line = format!(
            "[{}] [{}] {message}\n",
            iso8601_utc(SystemTime::now()),
            self.rid
        );
        if let Some(file) = self.writer() {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }

    fn writer(&mut self) -> Option<&mut File> {
        if self.writer.is_none() && !self.failed {
            self.writer = self.open();
            self.failed = self.writer.is_none();
        }
        self.writer.as_mut()
    }

    fn open(&self) -> Option<File> {
        let path = self.path.as_ref()?;
        fs::create_dir_all(path.parent()?).ok()?;
        if fs::metadata(path).is_ok_and(|metadata| metadata.len() > ROTATE_BYTES) {
            let mut old = path.clone().into_os_string();
            old.push(".old");
            let _ = fs::rename(path, old);
        }
        OpenOptions::new().create(true).append(true).open(path).ok()
    }
}

pub struct StartInfo<'a> {
    pub pid: u32,
    pub version: &'a str,
    pub args: &'a [String],
    pub url: &'a str,
    pub player: &'a str,
    pub format_arg: Option<&'a str>,
}

pub fn start_banner(info: &StartInfo<'_>) -> String {
    let host = if info.url.is_empty() {
        "<none>".to_owned()
    } else {
        bare_host(info.url)
    };
    format!(
        "START pid={} ver={} argc={} url-host={host} player={} format={}",
        info.pid,
        info.version,
        info.args.len(),
        info.player,
        format_field(info.format_arg)
    )
}

fn format_field(format_arg: Option<&str>) -> String {
    let Some(format_arg) = format_arg else {
        return "<none>".to_owned();
    };
    let lower = format_arg.to_ascii_lowercase();
    if WITHHELD_FORMAT_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return "<withheld>".to_owned();
    }
    let mut kept: String = format_arg.chars().take(MAX_FORMAT_CHARS).collect();
    if kept.len() < format_arg.len() {
        kept.push_str("...");
    }
    format!("{kept:?}")
}

pub fn is_http(arg: &str) -> bool {
    let starts = |part: &str| {
        arg.get(..part.len())
            .is_some_and(|host| host.eq_ignore_ascii_case(part))
    };
    starts("http://") || starts("https://")
}

pub fn extract_url(args: &[String]) -> &str {
    args.iter()
        .find(|text| is_http(text))
        .map_or("", String::as_str)
}
