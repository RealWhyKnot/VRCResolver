use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::logutil::{UtcStamp, iso8601_utc};

pub type Snapshot = Arc<dyn Fn() -> String + Send + Sync>;

#[derive(Clone)]
pub struct Crash {
    snapshot: Arc<Mutex<Option<Snapshot>>>,
}

pub struct Report<'text> {
    pub component: &'text str,
    pub kind: &'text str,
    pub terminating: bool,
    pub pid: u32,
    pub version: &'text str,
    pub basedir: &'text str,
    pub os: &'text str,
    pub snapshot: Option<String>,
    pub detail: &'text str,
}

impl Crash {
    pub fn install(dir: PathBuf, component: &str, version: &str) -> Crash {
        let crash = Crash {
            snapshot: Arc::new(Mutex::new(None)),
        };
        if fs::create_dir_all(&dir).is_err() {
            return crash;
        }
        let snapshot = std::sync::Arc::clone(&crash.snapshot);
        let component = component.to_owned();
        let version = version.to_owned();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |information| {
            let current = snapshot.lock().ok().and_then(|guard| guard.clone());
            write(&dir, &component, &version, information, current.as_ref());
            previous(information);
        }));
        crash
    }

    pub fn set_snapshot(&self, snapshot: Option<Snapshot>) {
        if let Ok(mut guard) = self.snapshot.lock() {
            *guard = snapshot;
        }
    }
}

fn write(
    dir: &Path,
    component: &str,
    version: &str,
    information: &PanicHookInfo<'_>,
    snapshot: Option<&Snapshot>,
) {
    let now = SystemTime::now();
    let path = dir.join(format!(
        "crash-{component}-{}.log",
        UtcStamp::at(now).file_stamp()
    ));
    let message = information
        .payload()
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| information.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(non-string panic payload)".to_owned());
    let location = information
        .location()
        .map(|location| format!("{}:{}", location.file(), location.line()))
        .unwrap_or_default();
    let thread = std::thread::current();
    let detail = format!(
        "panic in thread '{}' at {location}: {message}\n\n{}",
        thread.name().unwrap_or("?"),
        std::backtrace::Backtrace::force_capture()
    );
    let basedir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|path| path.display().to_string()))
        .unwrap_or_default();
    let report = Report {
        component,
        kind: "panic",
        terminating: true,
        pid: std::process::id(),
        version,
        basedir: &basedir,
        os: std::env::consts::OS,
        snapshot: snapshot.map(|callback| callback()),
        detail: &detail,
    };
    let profile = std::env::var("USERPROFILE").ok();
    let user = std::env::var("USERNAME").ok();
    let text = redact(&render(&report, now), profile.as_deref(), user.as_deref());
    if let Ok(mut file) = fs::File::create(path) {
        let _ = file.write_all(text.as_bytes());
    }
}

pub fn render(report: &Report<'_>, at: SystemTime) -> String {
    let mut text = String::new();
    text.push_str("=== vrcresolver crash log ===\n");
    let _ = writeln!(text, "timestamp:    {}", iso8601_utc(at));
    let _ = writeln!(text, "component:    {}", report.component);
    let _ = writeln!(text, "kind:         {}", report.kind);
    let _ = writeln!(
        text,
        "terminating:  {}",
        if report.terminating { "True" } else { "False" }
    );
    let _ = writeln!(text, "pid:          {}", report.pid);
    let _ = writeln!(text, "version:      {}", report.version);
    let _ = writeln!(text, "basedir:      {}", report.basedir);
    let _ = writeln!(text, "os:           {}", report.os);
    if let Some(snapshot) = &report.snapshot {
        text.push_str("\n--- state snapshot ---\n");
        text.push_str(snapshot);
        text.push('\n');
    }
    text.push('\n');
    text.push_str(report.detail);
    text.push('\n');
    text
}

pub fn redact(text: &str, user_profile: Option<&str>, user_name: Option<&str>) -> String {
    let mut output = text.to_owned();
    if let Some(part) = user_profile.filter(|part| !part.is_empty()) {
        output = replace_ignore_case(&output, part, "%USERPROFILE%");
    }
    if let Some(url) = user_name.filter(|url| url.chars().count() >= 3) {
        output = replace_ignore_case(&output, url, "<user>");
    }
    output
}

fn replace_ignore_case(haystack: &str, needle: &str, with: &str) -> String {
    let lower_hay = haystack.to_ascii_lowercase();
    let lower_needle = needle.to_ascii_lowercase();
    if lower_needle.is_empty() {
        return haystack.to_owned();
    }
    let mut output = String::with_capacity(haystack.len());
    let mut index = 0;
    while let Some(off) = lower_hay[index..].find(&lower_needle) {
        output.push_str(&haystack[index..index + off]);
        output.push_str(with);
        index += off + lower_needle.len();
    }
    output.push_str(&haystack[index..]);
    output
}
