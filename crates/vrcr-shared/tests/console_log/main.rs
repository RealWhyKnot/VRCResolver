use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tempfile::TempDir;
use vrcr_shared::console::{
    self, Banner, Color, Component, Console, Outcome, Overlay, ResolveStatus, Style,
};
use vrcr_shared::crash::{self, Report};
use vrcr_shared::log::{self, Log};
use vrcr_shared::logutil::UtcStamp;
use vrcr_shared::wininet::{self, DwordStore};

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .map_err(|error| io::Error::other(error.to_string()))?
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Buffer {
    fn text(&self) -> String {
        self.0
            .lock()
            .map(|guard| String::from_utf8_lossy(&guard).into_owned())
            .unwrap_or_default()
    }
}

fn fixed_clock() -> String {
    "12:34:56".to_owned()
}

fn console(style: Style) -> (Console, Buffer) {
    let buffer = Buffer::default();
    (
        Console::new(Box::new(buffer.clone()), style, fixed_clock),
        buffer,
    )
}

#[derive(Default)]
struct Counts {
    clear: u32,
    render: u32,
}

struct Counting(Arc<Mutex<Counts>>);

impl Overlay for Counting {
    fn clear(&mut self, _: &mut dyn Write) -> io::Result<()> {
        if let Ok(mut guard) = self.0.lock() {
            guard.clear += 1;
        }
        Ok(())
    }
    fn render(&mut self, output: &mut dyn Write) -> io::Result<()> {
        if let Ok(mut guard) = self.0.lock() {
            guard.render += 1;
        }
        write!(output, "> ")
    }
}

struct Broken;

impl Overlay for Broken {
    fn clear(&mut self, _: &mut dyn Write) -> io::Result<()> {
        Err(io::Error::other("gone"))
    }
    fn render(&mut self, _: &mut dyn Write) -> io::Result<()> {
        Ok(())
    }
}

fn spaces(count: usize) -> String {
    " ".repeat(count)
}

fn outcome(status: ResolveStatus) -> Outcome<'static> {
    Outcome {
        height: None,
        host: "youtube.com",
        player: "avpro",
        status,
        via_cache: false,
        via_lh_yt: false,
        elapsed: Duration::from_millis(1234),
        reason: None,
        public_message: None,
    }
}

#[derive(Default)]
struct Fake {
    value: Option<u32>,
}

impl DwordStore for Fake {
    fn get(&self) -> Option<u32> {
        self.value
    }
    fn set(&mut self, number: u32) -> io::Result<()> {
        self.value = Some(number);
        Ok(())
    }
    fn delete(&mut self) -> io::Result<()> {
        self.value = None;
        Ok(())
    }
}

fn marker(dir: &TempDir) -> std::path::PathBuf {
    dir.path().join("state").join(wininet::MARKER_FILE)
}

fn run_ensure(store: &mut Fake, path: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    wininet::ensure(store, path, &mut |line| lines.push(line))
        .unwrap_or_else(|error| panic!("{error}"));
    lines
}

fn run_restore(store: Option<&mut Fake>, path: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    let store = store.map(|fake| -> &mut dyn DwordStore { fake });
    wininet::restore(store, path, &mut |line| lines.push(line))
        .unwrap_or_else(|error| panic!("{error}"));
    lines
}

mod console_cases;

mod logging_cases;

mod wininet_cases;

mod presentation_cases;

mod notice_cases;
