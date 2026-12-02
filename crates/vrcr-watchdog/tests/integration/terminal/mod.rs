use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::common::mesh::Capture;
use tempfile::TempDir;
use vrcr_shared::console::Color;
use vrcr_shared::windows::KeyEvent;
use vrcr_watchdog::maintenance::update::CheckStart;
use vrcr_watchdog::reports::ReportsSwitch;
use vrcr_watchdog::settings::Store;
use vrcr_watchdog::stats::{Activity, Bandwidth, Stats};
use vrcr_watchdog::terminal::blocks::{self, Item};
use vrcr_watchdog::terminal::commands::{Registry, edit_distance};
use vrcr_watchdog::terminal::input::{InputBuffer, MAX_INPUT_CHARS};
use vrcr_watchdog::terminal::overlay::{OverlayLine, park_caret, write_runs};
use vrcr_watchdog::terminal::renderer::{console_width, describe_age, status_rows, usable_width};
use vrcr_watchdog::terminal::status::{self, FrameGate, LineInput, PROMPT};
use vrcr_watchdog::terminal::text::{
    self, ASCII, CommandLine, Frame, Run, UNICODE, activity_glyph, pulse_color, sparkline,
    trim_left, trim_right,
};
use vrcr_watchdog::terminal::{
    Core, HistoryStore, Key, KeyDecoder, Services, animations_allowed, interactive_allowed,
};

fn start_time() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_760_000_000)
}

fn fixed_now() -> SystemTime {
    start_time()
}

fn temporary_directory() -> TempDir {
    TempDir::new().unwrap_or_else(|error| panic!("{error}"))
}

fn idle() -> Activity {
    Activity::default()
}

fn no_bandwidth() -> Bandwidth {
    Bandwidth {
        current: 0,
        peak: 0,
        history: vec![0; 24],
    }
}

fn line<'a>(input: &'a str, width: usize) -> LineInput<'a> {
    LineInput {
        mesh_connected: true,
        spinner: 0,
        width,
        input,
        animations: true,
        unicode: false,
        ghost: "",
        cursor: Some(input.chars().count()),
    }
}

struct Harness {
    _dir: TempDir,
    output: Capture,
    core: Core,
    settings: Arc<Store>,
    stats: Arc<Stats>,
    repairs: Arc<AtomicUsize>,
    update_checks: Arc<AtomicUsize>,
    update_start: Arc<Mutex<CheckStart>>,
    reports: ReportsSwitch,
}

fn harness_with(width: Option<usize>) -> Harness {
    harness_styled(width, vrcr_shared::console::Style::plain())
}

fn harness_styled(width: Option<usize>, style: vrcr_shared::console::Style) -> Harness {
    let dir = temporary_directory();
    let output = Capture::default();
    let console = output.console_with_style(style);
    let settings = Arc::new(Store::new(
        dir.path().join("settings.json"),
        Box::new(|_| {}),
    ));
    let stats = Arc::new(Stats::new(start_time()));
    let repairs = Arc::new(AtomicUsize::new(0));
    let repair_counter = Arc::clone(&repairs);
    let update_checks = Arc::new(AtomicUsize::new(0));
    let check_counter = Arc::clone(&update_checks);
    let update_start = Arc::new(Mutex::new(CheckStart::Started));
    let check_result = Arc::clone(&update_start);
    let reports = ReportsSwitch::default();
    let history = HistoryStore::new(&dir.path().join("terminal"));
    let width_fn: fn() -> Option<usize> = if width.is_some() {
        || Some(100)
    } else {
        || None
    };
    let services = Services {
        console,
        stats: std::sync::Arc::clone(&stats),
        settings: std::sync::Arc::clone(&settings),
        mesh_connected: Arc::new(|| true),
        repair: Arc::new(move || {
            repair_counter.fetch_add(1, Ordering::SeqCst);
        }),
        update_check: Arc::new(move || {
            check_counter.fetch_add(1, Ordering::SeqCst);
            *check_result
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }),
        reports: reports.clone(),
        width: width_fn,
        animations_available: false,
        now: fixed_now,
    };
    let core = Core::new(services, history);
    Harness {
        _dir: dir,
        output,
        core,
        settings,
        stats,
        repairs,
        update_checks,
        update_start,
        reports,
    }
}

fn harness() -> Harness {
    harness_with(None)
}

impl Harness {
    fn typed(&self, text: &str) {
        for character in text.chars() {
            self.core.handle_key(Key::Char(character));
        }
    }

    fn run(&self, text: &str) {
        self.typed(text);
        self.core.handle_key(Key::Enter);
    }
}

mod commands_cases;

mod history_cases;

mod input_cases;

mod rendering_cases;

mod animation_cases;

mod text_cases;
