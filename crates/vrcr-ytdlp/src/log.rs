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

pub struct StartInformation<'text> {
    pub pid: u32,
    pub version: &'text str,
    pub arguments: &'text [String],
    pub url: &'text str,
    pub player: &'text str,
    pub format_argument: Option<&'text str>,
}

pub fn start_banner(information: &StartInformation<'_>) -> String {
    let host = if information.url.is_empty() {
        "<none>".to_owned()
    } else {
        bare_host(information.url)
    };
    format!(
        "START pid={} ver={} argc={} url-host={host} player={} format={}",
        information.pid,
        information.version,
        information.arguments.len(),
        information.player,
        format_field(information.format_argument)
    )
}

fn format_field(format_argument: Option<&str>) -> String {
    let Some(format_argument) = format_argument else {
        return "<none>".to_owned();
    };
    let lower = format_argument.to_ascii_lowercase();
    if WITHHELD_FORMAT_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return "<withheld>".to_owned();
    }
    let mut kept: String = format_argument.chars().take(MAX_FORMAT_CHARS).collect();
    if kept.len() < format_argument.len() {
        kept.push_str("...");
    }
    format!("{kept:?}")
}

pub fn is_http(argument: &str) -> bool {
    let starts = |part: &str| {
        argument
            .get(..part.len())
            .is_some_and(|host| host.eq_ignore_ascii_case(part))
    };
    starts("http://") || starts("https://")
}

pub fn extract_url(arguments: &[String]) -> &str {
    arguments
        .iter()
        .find(|text| is_http(text))
        .map_or("", String::as_str)
}
