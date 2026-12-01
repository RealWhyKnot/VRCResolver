use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use vrcr_shared::console::Console;
use vrcr_shared::log::Log;
use vrcr_shared::windows::Elevated;
use vrcr_watchdog::hosts::{
    self, ADD_ARGUMENT, HostsControl, HostsManager, HostsTicker, REMOVE_ARGUMENT,
    line_is_bypass_entry,
};

use crate::common::mesh::{Capture, lock};

const GIVE_UP: &str = "Run repair to try again.";

fn capture_console() -> (Console, Capture) {
    let output = Capture::default();
    (output.console(), output)
}

#[test]
fn bypass_line_table() {
    let cases: &[(&str, bool)] = &[
        ("127.0.0.1 localhost.youtube.com", true),
        ("127.0.0.1\tlocalhost.youtube.com", true),
        ("127.0.0.1   localhost.youtube.com   # vrcresolver", true),
        ("127.0.0.1   localhost.youtube.com   # WKVRCProxy", true),
        ("127.0.0.1 localhost.youtube.com  # any other comment", true),
        ("    127.0.0.1 localhost.youtube.com", true),
        (
            "127.0.0.1 some.other.host localhost.youtube.com extra.host",
            true,
        ),
        ("127.0.0.1 LocalHost.YouTube.com", true),
        ("127.0.0.1 localhost.youtube.com#WKVRCProxy", true),
        ("127.0.0.1 localhost.youtube.com\r", false),
        ("", false),
        ("   ", false),
        ("\t\t", false),
        ("# 127.0.0.1 localhost.youtube.com", false),
        ("    # 127.0.0.1 localhost.youtube.com", false),
        ("#127.0.0.1 localhost.youtube.com", false),
        ("127.0.0.2 localhost.youtube.com", false),
        ("0.0.0.0 localhost.youtube.com", false),
        ("192.168.1.1 localhost.youtube.com", false),
        ("::1 localhost.youtube.com", false),
        ("127.0.0.1 notlocalhost.youtube.com", false),
        ("127.0.0.1 localhost.youtube.com.evil.com", false),
        ("127.0.0.1 prefixlocalhost.youtube.com", false),
        ("127.0.0.1", false),
        ("localhost.youtube.com", false),
        ("127.0.0.1 example.com", false),
        ("# WKVRCProxy hosts entry follows", false),
        ("127.0.0.1 #localhost.youtube.com", false),
    ];
    for (line, expected) in cases {
        assert_eq!(line_is_bypass_entry(line), *expected, "{line:?}");
    }
    assert!(hosts::contains_bypass_entry(
        "# hosts\r\n127.0.0.1 localhost\r\n127.0.0.1 localhost.youtube.com\r\n"
    ));
}

fn hosts_file(dir: &TempDir, body: &str) -> std::path::PathBuf {
    let path = dir.path().join("hosts");
    fs::write(&path, body).unwrap_or_else(|error| panic!("{error}"));
    path
}

#[test]
fn add_child_appends_once_with_crlf() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let path = hosts_file(&dir, "# hosts\r\n127.0.0.1 localhost");
    let (console, output) = capture_console();
    assert_eq!(hosts::read_bypass_state(&path), Ok(false));
    assert_eq!(hosts::run_add(&path, &console), 0);
    assert_eq!(hosts::run_add(&path, &console), 0);
    let text = fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        text,
        "# hosts\r\n127.0.0.1 localhost\r\n127.0.0.1 localhost.youtube.com # VRCResolver\r\n"
    );
    assert_eq!(hosts::read_bypass_state(&path), Ok(true));
    assert_eq!(output.logs(), "");

    let missing = dir.path().join("etc").join("hosts");
    assert_eq!(hosts::read_bypass_state(&missing), Ok(false));
    assert_eq!(hosts::run_add(&missing, &console), 1);
    assert!(
        output.logs().contains("[hosts]") && output.logs().contains("add failed: "),
        "{}",
        output.logs()
    );
}

#[test]
fn remove_child_drops_every_entry_and_keeps_the_rest() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let original = "# header\r\n127.0.0.1 localhost.youtube.com # WKVRCProxy\r\n10.0.0.1 nas\r\n# 127.0.0.1 localhost.youtube.com\r\n127.0.0.1 x localhost.youtube.com\r\n";
    let path = hosts_file(&dir, original);
    let (console, output) = capture_console();
    assert_eq!(hosts::run_remove(&path, &console), 0);
    assert_eq!(
        fs::read_to_string(&path).unwrap_or_default(),
        "# header\r\n10.0.0.1 nas\r\n# 127.0.0.1 localhost.youtube.com\r\n"
    );
    let before = fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok();
    assert_eq!(hosts::run_remove(&path, &console), 0);
    assert_eq!(
        fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok(),
        before
    );
    assert_eq!(hosts::run_remove(&dir.path().join("absent"), &console), 0);
    assert_eq!(output.logs(), "");

    let lf = hosts_file(&dir, "a\n127.0.0.1 localhost.youtube.com\nb\n");
    assert_eq!(hosts::run_remove(&lf, &console), 0);
    assert_eq!(fs::read_to_string(&lf).unwrap_or_default(), "a\r\nb\r\n");
}

#[test]
fn unreadable_hosts_file_reports_the_error() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let err = hosts::read_bypass_state(dir.path())
        .err()
        .unwrap_or_default();
    assert_ne!(err, "");
}

struct Script {
    active: Arc<AtomicBool>,
    arguments: Arc<Mutex<Vec<String>>>,
}

fn manager(state: EntryState, outcome: Elevated) -> (HostsManager, Script, Capture) {
    let active = Arc::new(AtomicBool::new(state.initially));
    let arguments = Arc::new(Mutex::new(Vec::new()));
    let (console, output) = capture_console();
    let read_flag = std::sync::Arc::clone(&active);
    let elevate_flag = std::sync::Arc::clone(&active);
    let seen = std::sync::Arc::clone(&arguments);
    let hosts_manager = HostsManager::new(
        Box::new(move || Ok(read_flag.load(Ordering::SeqCst))),
        Box::new(move |argument| {
            lock(&seen).push(argument.to_owned());
            if state.adds_entry {
                elevate_flag.store(argument == ADD_ARGUMENT, Ordering::SeqCst);
            }
            outcome.clone()
        }),
        console,
    );
    (hosts_manager, Script { active, arguments }, output)
}

impl Script {
    fn arguments(&self) -> Vec<String> {
        lock(&self.arguments).clone()
    }
}

#[test]
fn declined_elevation_is_recorded_for_the_session() {
    let (hosts_manager, script, output) = manager(
        EntryState {
            initially: false,
            adds_entry: false,
        },
        Elevated::Declined,
    );
    hosts_manager.ensure_entry();
    assert_eq!(script.arguments(), vec![ADD_ARGUMENT]);
    assert!(hosts_manager.declined_this_session());
    assert!(!hosts_manager.prompt_in_flight());
    let text = output.logs();
    assert!(text.contains("Permission declined. The hosts entry was left unchanged."));
    assert!(output.text().contains("Type repair to be asked again."));
    assert!(!text.contains("entry not present after elevation"));
}

#[test]
fn prompt_that_leaves_no_entry_is_a_decline() {
    for outcome in [Elevated::Exited(0), Elevated::TimedOut] {
        let timed_out = outcome == Elevated::TimedOut;
        let (hosts_manager, _, output) = manager(
            EntryState {
                initially: false,
                adds_entry: false,
            },
            outcome,
        );
        hosts_manager.ensure_entry();
        assert!(hosts_manager.declined_this_session());
        let text = output.logs();
        assert!(text.contains(
            "entry not present after elevation -- public-instance support may not work."
        ));
        assert_eq!(
            text.contains(
                "elevation child still running after 60s -- continuing without hosts entry."
            ),
            timed_out
        );
    }
    let (hosts_manager, _, output) = manager(
        EntryState {
            initially: false,
            adds_entry: false,
        },
        Elevated::Failed("no shell".to_owned()),
    );
    hosts_manager.ensure_entry();
    assert!(hosts_manager.declined_this_session());
    assert!(output.logs().contains("elevation error: no shell"));
    assert!(!output.logs().contains("entry not present"));
}

#[test]
fn prompt_that_adds_the_entry_is_not_a_decline() {
    let (hosts_manager, script, output) = manager(
        EntryState {
            initially: false,
            adds_entry: true,
        },
        Elevated::Exited(0),
    );
    hosts_manager.ensure_entry();
    assert!(!hosts_manager.declined_this_session());
    assert!(script.active.load(Ordering::SeqCst));
    assert!(
        output
            .logs()
            .contains("added 127.0.0.1 localhost.youtube.com")
    );
}

#[test]
fn existing_entry_never_prompts() {
    let (hosts_manager, script, output) = manager(
        EntryState {
            initially: true,
            adds_entry: true,
        },
        Elevated::Exited(0),
    );
    hosts_manager.ensure_entry();
    assert_eq!(script.arguments(), <[std::string::String; 0]>::default());
    assert!(!hosts_manager.declined_this_session());
    assert_eq!(output.logs(), "");
}

#[test]
fn remove_only_elevates_when_the_entry_exists() {
    let (hosts_manager, script, _) = manager(
        EntryState {
            initially: false,
            adds_entry: true,
        },
        Elevated::Exited(0),
    );
    hosts_manager.remove_entry_if_present();
    assert_eq!(script.arguments(), <[std::string::String; 0]>::default());
    script.active.store(true, Ordering::SeqCst);
    hosts_manager.remove_entry_if_present();
    assert_eq!(script.arguments(), vec![REMOVE_ARGUMENT]);
    assert!(!script.active.load(Ordering::SeqCst));
}

#[test]
fn concurrent_callers_share_one_prompt() {
    let active = Arc::new(AtomicBool::new(false));
    let prompts = Arc::new(AtomicU32::new(0));
    let (console, _) = capture_console();
    let (read_flag, flag, count) = (
        std::sync::Arc::clone(&active),
        active,
        std::sync::Arc::clone(&prompts),
    );
    let hosts_manager = Arc::new(HostsManager::new(
        Box::new(move || Ok(read_flag.load(Ordering::SeqCst))),
        Box::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(150));
            flag.store(true, Ordering::SeqCst);
            Elevated::Exited(0)
        }),
        console,
    ));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let hosts_manager = std::sync::Arc::clone(&hosts_manager);
            std::thread::spawn(move || hosts_manager.ensure_entry())
        })
        .collect();
    for handle in threads {
        let _ = handle.join();
    }
    assert_eq!(prompts.load(Ordering::SeqCst), 1);
    assert!(!hosts_manager.prompt_in_flight());
}

type OnEnsure = Option<Box<dyn Fn(&Harness) -> Result<(), String> + Send>>;

#[derive(Default)]
struct Harness {
    present: AtomicBool,
    active: AtomicBool,
    in_flight: AtomicBool,
    declined: AtomicBool,
    unreadable: AtomicBool,
    ensure_calls: AtomicU32,
    on_ensure: Mutex<OnEnsure>,
    now: Mutex<u64>,
}

impl Harness {
    fn calls(&self) -> u32 {
        self.ensure_calls.load(Ordering::SeqCst)
    }

    fn set_on_ensure(&self, callback: OnEnsure) {
        *lock(&self.on_ensure) = callback;
    }

    fn advance(&self, secs: u64) {
        *lock(&self.now) += secs;
    }

    fn set(flag: &AtomicBool, value: bool) {
        flag.store(value, Ordering::SeqCst);
    }
}

impl HostsControl for Harness {
    fn read_state(&self) -> Result<bool, String> {
        if self.unreadable.load(Ordering::SeqCst) {
            return Err("PermissionDenied: denied".to_owned());
        }
        Ok(self.present.load(Ordering::SeqCst))
    }

    fn ensure_entry(&self) -> Result<(), String> {
        self.ensure_calls.fetch_add(1, Ordering::SeqCst);
        self.advance(1);
        match &*lock(&self.on_ensure) {
            Some(callback) => callback(self),
            None => Ok(()),
        }
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    fn prompt_in_flight(&self) -> bool {
        self.in_flight.load(Ordering::SeqCst)
    }

    fn declined_this_session(&self) -> bool {
        self.declined.load(Ordering::SeqCst)
    }
}

fn ticker(harness: &Arc<Harness>) -> (HostsTicker, Capture) {
    let (console, output) = capture_console();
    let clock = Arc::<Harness>::clone(harness);
    let now: vrcr_watchdog::clock::Now =
        Arc::new(move || SystemTime::UNIX_EPOCH + Duration::from_secs(*lock(&clock.now)));
    (
        HostsTicker::new(
            Arc::<Harness>::clone(harness),
            now,
            console,
            Log::disabled(),
        ),
        output,
    )
}

fn give_up_lines(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.contains(GIVE_UP))
        .map(str::to_owned)
        .collect()
}

fn assert_single_ascii_give_up(text: &str) {
    let lines = give_up_lines(text);
    assert_eq!(lines.len(), 1, "{text}");
    let message = &lines[0][lines[0].find("tick:").unwrap_or_default()..];
    assert!(message.is_ascii(), "{message}");
}

#[test]
fn ticker_does_not_reprompt_after_a_decline() {
    let harness = Arc::new(Harness::default());
    let (hosts_ticker, output) = ticker(&harness);
    hosts_ticker.tick();
    harness.advance(3600);
    hosts_ticker.tick();
    harness.advance(3600);
    hosts_ticker.tick();
    assert_eq!(harness.calls(), 1);
    let text = output.logs();
    assert_single_ascii_give_up(&text);
    assert!(text.contains("tick: re-add failed (UAC declined or write blocked)"));
    assert!(!text.contains("next attempt in"));
}

#[test]
fn ticker_waits_while_the_startup_prompt_is_open() {
    let harness = Arc::new(Harness::default());
    Harness::set(&harness.in_flight, true);
    let (hosts_ticker, output) = ticker(&harness);
    hosts_ticker.tick();
    harness.advance(60);
    hosts_ticker.tick();
    assert_eq!(harness.calls(), 0);
    assert!(!output.logs().contains("failed"));
    assert!(!output.logs().contains(GIVE_UP));

    Harness::set(&harness.in_flight, false);
    harness.set_on_ensure(Some(Box::new(|harness| {
        Harness::set(&harness.active, true);
        Harness::set(&harness.present, true);
        Ok(())
    })));
    hosts_ticker.tick();
    assert_eq!(harness.calls(), 1);
    assert!(
        output.logs().contains("tick: re-add succeeded in 1000 ms"),
        "{}",
        output.logs()
    );
}

#[test]
fn declined_startup_prompt_is_not_followed_by_another() {
    let harness = Arc::new(Harness::default());
    Harness::set(&harness.in_flight, true);
    let (hosts_ticker, output) = ticker(&harness);
    hosts_ticker.tick();
    assert!(!output.logs().contains(GIVE_UP));
    Harness::set(&harness.in_flight, false);
    Harness::set(&harness.declined, true);
    hosts_ticker.tick();
    harness.advance(3600);
    hosts_ticker.tick();
    hosts_ticker.tick();
    assert_eq!(harness.calls(), 0);
    assert_single_ascii_give_up(&output.logs());
    assert!(!output.logs().contains("re-adding"));
}

#[test]
fn prompt_taken_over_by_another_caller_is_not_a_failed_attempt() {
    let harness = Arc::new(Harness::default());
    let (hosts_ticker, output) = ticker(&harness);
    harness.set_on_ensure(Some(Box::new(|harness| {
        Harness::set(&harness.in_flight, true);
        Ok(())
    })));
    hosts_ticker.tick();
    assert_eq!(harness.calls(), 1);
    assert!(!output.logs().contains(GIVE_UP));
    Harness::set(&harness.in_flight, false);
    harness.set_on_ensure(None);
    hosts_ticker.tick();
    assert_eq!(harness.calls(), 2);
    assert!(output.logs().contains(GIVE_UP));
}

#[test]
fn successful_readd_is_not_repeated() {
    let harness = Arc::new(Harness::default());
    let (hosts_ticker, output) = ticker(&harness);
    harness.set_on_ensure(Some(Box::new(|harness| {
        Harness::set(&harness.active, true);
        Harness::set(&harness.present, true);
        Ok(())
    })));
    hosts_ticker.tick();
    harness.advance(3600);
    hosts_ticker.tick();
    assert_eq!(harness.calls(), 1);
    let text = output.logs();
    assert!(text.contains("tick: localhost.youtube.com missing -- re-adding"));
    assert!(text.contains("re-add succeeded"));
    assert_eq!(text.matches("entry present").count(), 0);
    assert!(!text.contains(GIVE_UP));
}

#[test]
fn readd_that_errors_counts_as_the_failed_attempt() {
    let harness = Arc::new(Harness::default());
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let log_path = dir.path().join("w.log");
    let (console, output) = capture_console();
    let log = Log::to_file(&log_path);
    let hosts_ticker = HostsTicker::new(
        Arc::<Harness>::clone(&harness),
        vrcr_watchdog::clock::system(),
        console,
        log.clone(),
    );
    harness.set_on_ensure(Some(Box::new(|_| Err("boom".to_owned()))));
    hosts_ticker.tick();
    hosts_ticker.tick();
    log.close();
    assert_eq!(harness.calls(), 1);
    assert_single_ascii_give_up(&output.logs());
    assert!(output.logs().contains("tick: re-add failed (boom)"));
    assert!(!output.logs().contains("re-add threw"));
    assert!(
        fs::read_to_string(&log_path)
            .unwrap_or_default()
            .contains("[hosts] re-add threw: boom")
    );
}

#[test]
fn present_and_unreadable_states_log_only_on_change() {
    let harness = Arc::new(Harness::default());
    Harness::set(&harness.present, true);
    let (hosts_ticker, output) = ticker(&harness);
    hosts_ticker.tick();
    hosts_ticker.tick();
    Harness::set(&harness.unreadable, true);
    hosts_ticker.tick();
    hosts_ticker.tick();
    Harness::set(&harness.unreadable, false);
    hosts_ticker.tick();
    let text = output.logs();
    assert_eq!(
        text.matches("tick: localhost.youtube.com entry present")
            .count(),
        2,
        "{text}"
    );
    assert_eq!(
        text.matches("tick: hosts file unreadable (PermissionDenied: denied) -- skipping check")
            .count(),
        1,
        "{text}"
    );
    assert_eq!(harness.calls(), 0);

    let fresh = Arc::new(Harness::default());
    Harness::set(&fresh.unreadable, true);
    let (hosts_ticker, output) = ticker(&fresh);
    hosts_ticker.tick();
    assert_eq!(output.logs(), "");
}

#[test]
fn ticker_thread_ticks_on_its_interval_and_stops_promptly() {
    let harness = Arc::new(Harness::default());
    Harness::set(&harness.in_flight, true);
    let (hosts_ticker, _) = ticker(&harness);
    let handle = Arc::new(hosts_ticker).start(Duration::from_millis(20));
    Harness::set(&harness.in_flight, false);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while harness.calls() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(harness.calls(), 1);
    assert!(handle.is_running());
    let started = std::time::Instant::now();
    handle.stop();
    assert!(started.elapsed() < Duration::from_secs(1));

    let slow = Arc::new(Harness::default());
    Harness::set(&slow.present, true);
    let (hosts_ticker, _) = ticker(&slow);
    let handle = Arc::new(hosts_ticker).start(Duration::from_secs(3600));
    let started = std::time::Instant::now();
    drop(handle);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[derive(Clone, Copy)]
struct EntryState {
    initially: bool,
    adds_entry: bool,
}
