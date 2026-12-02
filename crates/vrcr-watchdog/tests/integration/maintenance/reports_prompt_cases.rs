use vrcr_watchdog::maintenance::reports_dialog::ReportsDecision;
use vrcr_watchdog::maintenance::reports_prompt::{ReportsPrompter, ask_and_announce};
use vrcr_watchdog::reports::{FORCED_NOTICE, OFF_NOTICE, ON_NOTICE, ReportsSwitch};
use vrcr_watchdog::settings::Store;

use super::*;

const SAVE_FAILED: &str =
    "Couldn't save your error reports choice. You'll be asked again next time.";

struct Rig {
    dir: TempDir,
    output: Capture,
    asked: Arc<AtomicUsize>,
    prompter: ReportsPrompter,
}

fn reports_store(dir: &TempDir) -> Arc<Store> {
    Arc::new(Store::new(
        dir.path().join("settings.json"),
        Box::new(|_| {}),
    ))
}

fn rig_in(
    dir: TempDir,
    interactive: bool,
    answer: impl Fn(&CancellationToken) -> ReportsDecision + Send + Sync + 'static,
) -> Rig {
    let (console, output) = capture_console();
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let prompter = ReportsPrompter {
        settings: reports_store(&dir),
        switch: ReportsSwitch::default(),
        interactive,
        closing: CancellationToken::new(),
        console,
        prompt: Arc::new(move |closing| {
            counted.fetch_add(1, Ordering::SeqCst);
            answer(closing)
        }),
    };
    Rig {
        dir,
        output,
        asked,
        prompter,
    }
}

fn rig(decision: ReportsDecision) -> Rig {
    rig_in(new_dir(), true, move |_| decision)
}

fn new_dir() -> TempDir {
    TempDir::new().unwrap_or_else(|error| panic!("{error}"))
}

fn run(rig: &Rig) {
    block_on(ask_and_announce(rig.prompter.clone()));
}

fn saved(dir: &TempDir) -> String {
    fs::read_to_string(dir.path().join("settings.json")).unwrap_or_default()
}

fn reopened(dir: &TempDir) -> (bool, bool) {
    let store = reports_store(dir);
    (store.reports_enabled(), store.reports_prompted())
}

#[test]
fn enabling_on_first_start_saves_the_choice_and_turns_reports_on() {
    let run_rig = rig(ReportsDecision::Enable);
    run(&run_rig);
    assert_eq!(run_rig.asked.load(Ordering::SeqCst), 1);
    assert!(run_rig.prompter.switch.is_enabled());
    assert_eq!(reopened(&run_rig.dir), (true, true));
    assert_eq!(
        saved(&run_rig.dir),
        r#"{"schema_version":1,"maintenance":{"include_prereleases":false},"reports":{"enabled":true,"prompted":true}}"#
    );
    let text = run_rig.output.text();
    assert!(text.contains(ON_NOTICE), "{text}");
    assert!(!text.contains(OFF_NOTICE), "{text}");
}

#[test]
fn keeping_reports_off_saves_the_answer_so_the_question_is_not_repeated() {
    let run_rig = rig(ReportsDecision::KeepOff);
    run(&run_rig);
    assert_eq!(run_rig.asked.load(Ordering::SeqCst), 1);
    assert!(!run_rig.prompter.switch.is_enabled());
    assert_eq!(reopened(&run_rig.dir), (false, true));
    let text = run_rig.output.text();
    assert!(text.contains(OFF_NOTICE), "{text}");
    assert!(!text.contains(ON_NOTICE), "{text}");
}

#[test]
fn a_dialog_that_fails_to_open_asks_again_next_start() {
    let run_rig = rig(ReportsDecision::Dismissed);
    run(&run_rig);
    assert_eq!(run_rig.asked.load(Ordering::SeqCst), 1);
    assert!(!run_rig.prompter.switch.is_enabled());
    assert_eq!(reopened(&run_rig.dir), (false, false));
    assert_eq!(saved(&run_rig.dir), "");
    assert!(run_rig.output.text().contains(OFF_NOTICE));
}

#[test]
fn later_starts_skip_the_question_and_still_show_the_state() {
    let first = rig(ReportsDecision::Enable);
    run(&first);
    let second = rig_in(first.dir, true, |_| ReportsDecision::KeepOff);
    second
        .prompter
        .switch
        .set_enabled(second.prompter.settings.reports_enabled());
    assert!(!second.prompter.should_ask());
    run(&second);
    assert_eq!(second.asked.load(Ordering::SeqCst), 0);
    assert!(second.prompter.switch.is_enabled());
    assert_eq!(reopened(&second.dir), (true, true));
    assert!(second.output.text().contains(ON_NOTICE));
}

#[test]
fn a_non_interactive_start_never_asks_but_still_shows_the_state() {
    let run_rig = rig_in(new_dir(), false, |_| ReportsDecision::Enable);
    assert!(!run_rig.prompter.should_ask());
    run(&run_rig);
    assert_eq!(run_rig.asked.load(Ordering::SeqCst), 0);
    assert!(!run_rig.prompter.switch.is_enabled());
    assert_eq!(reopened(&run_rig.dir), (false, false));
    assert!(run_rig.output.text().contains(OFF_NOTICE));
}

#[test]
fn closing_before_the_question_skips_it_and_the_notice() {
    let run_rig = rig(ReportsDecision::Enable);
    run_rig.prompter.closing.cancel();
    assert!(!run_rig.prompter.should_ask());
    run(&run_rig);
    assert_eq!(run_rig.asked.load(Ordering::SeqCst), 0);
    assert_eq!(reopened(&run_rig.dir), (false, false));
    let text = run_rig.output.text();
    assert!(!text.contains(OFF_NOTICE), "{text}");
    assert!(!text.contains(ON_NOTICE), "{text}");
}

#[test]
fn closing_while_the_dialog_is_open_keeps_reports_off_and_asks_next_time() {
    let run_rig = rig_in(new_dir(), true, |closing| {
        closing.cancel();
        ReportsDecision::KeepOff
    });
    assert_eq!(run_rig.prompter.ask(), Some(ReportsDecision::Dismissed));
    assert_eq!(run_rig.asked.load(Ordering::SeqCst), 1);
    assert!(!run_rig.prompter.switch.is_enabled());
    assert_eq!(reopened(&run_rig.dir), (false, false));
    assert_eq!(saved(&run_rig.dir), "");
}

#[test]
fn closing_after_an_enable_click_does_not_turn_reports_on() {
    let run_rig = rig_in(new_dir(), true, |closing| {
        closing.cancel();
        ReportsDecision::Enable
    });
    run(&run_rig);
    assert!(!run_rig.prompter.switch.is_enabled());
    assert_eq!(reopened(&run_rig.dir), (false, false));
    assert!(!run_rig.output.text().contains(ON_NOTICE));
}

#[test]
fn the_state_is_shown_on_every_start() {
    let mut dir = new_dir();
    for start in 0..3 {
        let run_rig = rig_in(dir, true, |_| ReportsDecision::KeepOff);
        run(&run_rig);
        let expected_questions = usize::from(start == 0);
        assert_eq!(run_rig.asked.load(Ordering::SeqCst), expected_questions);
        assert_eq!(run_rig.output.text().matches(OFF_NOTICE).count(), 1);
        let logs = run_rig.output.logs();
        assert!(logs.contains(OFF_NOTICE), "{logs}");
        dir = run_rig.dir;
    }
}

#[test]
fn a_choice_that_cannot_be_saved_still_applies_and_asks_again_next_time() {
    let dir = new_dir();
    fs::create_dir(dir.path().join("settings.json.new")).unwrap_or_else(|error| panic!("{error}"));
    let run_rig = rig_in(dir, true, |_| ReportsDecision::Enable);
    run(&run_rig);
    assert!(run_rig.prompter.switch.is_enabled());
    assert!(!run_rig.prompter.settings.reports_prompted());
    assert_eq!(reopened(&run_rig.dir), (false, false));
    let text = run_rig.output.text();
    assert!(text.contains(SAVE_FAILED), "{text}");
    assert!(text.contains(ON_NOTICE), "{text}");
}

#[test]
fn the_environment_turns_reports_on_for_one_run_without_saving() {
    let dir = new_dir();
    let settings = reports_store(&dir);
    let (console, output) = capture_console();
    let switch = ReportsSwitch::default();
    switch.seed(&settings, Some("1"), &console);
    assert!(switch.is_enabled());
    assert!(switch.is_forced());
    assert_eq!(switch.notice(), FORCED_NOTICE);
    assert_eq!(saved(&dir), "");
    assert!(!settings.reports_prompted());
    assert!(output.logs().contains("VRCRESOLVER_ANONYMOUS_REPORTING=1"));
    for environment in [None, Some("0"), Some(""), Some("true")] {
        switch.seed(&settings, environment, &console);
        assert!(!switch.is_enabled(), "{environment:?}");
        assert!(!switch.is_forced(), "{environment:?}");
    }
    settings
        .record_reports_choice(true)
        .unwrap_or_else(|error| panic!("{error}"));
    switch.seed(&settings, None, &console);
    assert!(switch.is_enabled());
    assert!(!switch.is_forced());
    assert_eq!(switch.notice(), ON_NOTICE);
}

#[test]
fn a_forced_environment_skips_the_popup_and_announces_the_override() {
    let run_rig = rig(ReportsDecision::KeepOff);
    run_rig.prompter.switch.seed(
        &run_rig.prompter.settings,
        Some("1"),
        &run_rig.prompter.console,
    );
    assert!(!run_rig.prompter.should_ask());
    run(&run_rig);
    assert_eq!(run_rig.asked.load(Ordering::SeqCst), 0);
    assert!(run_rig.prompter.switch.is_enabled());
    assert!(!run_rig.prompter.settings.reports_prompted());
    let text = run_rig.output.text();
    assert!(text.contains(FORCED_NOTICE), "{text}");
    assert!(!text.contains(ON_NOTICE), "{text}");
}
