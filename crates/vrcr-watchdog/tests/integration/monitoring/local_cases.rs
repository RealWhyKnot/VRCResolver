use vrcr_watchdog::local::store::{FAILURES_BEFORE_REST, Manifests};

use super::*;

const WATCH: &str = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";

struct LocalRig {
    rig: Rig,
    plays: Arc<Manifests>,
    monitor: VrcLogMonitor,
}

impl LocalRig {
    fn new() -> LocalRig {
        let rig = Rig::new().with_cache().with_gate();
        let plays = Arc::new(Manifests::default());
        let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
        dependencies.local = Some(Arc::clone(&plays));
        let monitor = rig.monitor_with(dependencies);
        LocalRig {
            rig,
            plays,
            monitor,
        }
    }

    fn open(&mut self) -> String {
        let token = self.plays.insert("#EXTM3U\n".to_owned(), WATCH);
        let url = format!("https://localhost.youtube.com:4443/play/local-{token}/master.m3u8");
        self.rig
            .feed(&mut self.monitor, &format!("[AVProVideo] Opening {url}\n"));
        self.rig.clock.advance(secs(2));
        url
    }

    fn fail(&mut self) {
        self.open();
        self.rig
            .feed(&mut self.monitor, "[AVProVideo] Error: Loading failed\n");
    }

    fn prefers_og(&self) -> bool {
        self.rig
            .hint
            .as_ref()
            .is_some_and(|hint| hint.should_prefer_og(WATCH))
    }
}

#[test]
fn a_failed_local_load_sends_the_next_try_to_the_stock_resolver() {
    let mut rig = LocalRig::new();
    assert!(!rig.prefers_og());
    rig.fail();
    assert!(rig.prefers_og());
    assert!(!rig.plays.is_resting());
    let text = rig.rig.output.logs();
    assert!(text.contains("load_failure ms=2000 url="), "{text}");
    assert!(text.contains(" og_hint=armed"), "{text}");
}

#[test]
fn a_stalled_local_load_sends_the_next_try_to_the_stock_resolver() {
    let mut rig = LocalRig::new();
    rig.open();
    rig.rig.tick(&mut rig.monitor, secs(300));
    assert!(rig.prefers_og());
    let text = rig.rig.output.logs();
    assert!(text.contains("silent_stall ms="), "{text}");
}

#[test]
fn local_plays_never_reach_the_server_or_its_health_gate() {
    let mut rig = LocalRig::new();
    for _ in 0..health::OPEN_THRESHOLD + FAILURES_BEFORE_REST {
        rig.fail();
    }
    rig.open();
    rig.rig.feed(&mut rig.monitor, "fwidth=1920 fheight=1080\n");
    rig.rig.tick(&mut rig.monitor, secs(60));
    assert_eq!(rig.rig.sink.all(), Vec::new());
    assert!(!rig.rig.gate_open());
}

#[test]
fn two_failed_local_loads_in_a_row_rest_the_local_step() {
    let mut rig = LocalRig::new();
    for _ in 1..FAILURES_BEFORE_REST {
        rig.fail();
    }
    assert!(!rig.plays.is_resting());
    rig.fail();
    assert!(rig.plays.is_resting());
}

#[test]
fn a_local_play_that_starts_clears_the_failure_count() {
    let mut rig = LocalRig::new();
    for _ in 1..FAILURES_BEFORE_REST {
        rig.fail();
    }
    rig.open();
    rig.rig.feed(&mut rig.monitor, "fwidth=1920 fheight=1080\n");
    for _ in 1..FAILURES_BEFORE_REST {
        rig.fail();
    }
    assert!(!rig.plays.is_resting());
    rig.open();
    rig.rig.feed(&mut rig.monitor, "fwidth=1920 fheight=1080\n");
    for _ in 1..FAILURES_BEFORE_REST {
        rig.fail();
    }
    assert!(!rig.plays.is_resting());
}

#[test]
fn a_local_address_the_watchdog_never_issued_changes_nothing() {
    let mut rig = LocalRig::new();
    for _ in 0..health::OPEN_THRESHOLD {
        rig.rig.feed(
            &mut rig.monitor,
            "[AVProVideo] Opening https://localhost.youtube.com:4443/play/local-unknown/master.m3u8\n",
        );
        rig.rig
            .feed(&mut rig.monitor, "[AVProVideo] Error: Loading failed\n");
    }
    assert!(!rig.prefers_og());
    assert!(!rig.plays.is_resting());
    assert!(!rig.rig.gate_open());
    assert_eq!(rig.rig.sink.all(), Vec::new());
}

#[test]
fn a_confirmed_local_play_clears_the_failure_hint_and_its_strikes() {
    let mut rig = LocalRig::new();
    let hint = rig.rig.hint.clone().unwrap_or_else(|| panic!("hint"));
    hint.record_load_failure(WATCH);
    assert!(rig.prefers_og());
    rig.open();
    rig.rig.feed(&mut rig.monitor, "fwidth=1280 fheight=720\n");
    assert!(!rig.prefers_og());
    assert_eq!(hint.strikes(WATCH), 0);
    assert!(rig.rig.file_log().contains("failure hint cleared"));
}
