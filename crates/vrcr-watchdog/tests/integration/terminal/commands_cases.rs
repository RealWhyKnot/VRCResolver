use super::*;

#[test]
fn command_line_splits_verb_and_arguments() {
    let command_line = CommandLine::parse("  /Update  beta ");
    assert_eq!(command_line.verb, "update");
    assert_eq!(command_line.arguments, "beta");
    let command_line = CommandLine::parse("help");
    assert_eq!(command_line.verb, "help");
    assert_eq!(command_line.arguments, "");
}

#[test]
fn registry_completes_commands_with_and_without_a_slash() {
    let registry = Registry::with_defaults();
    for (prefix, command) in [
        ("he", "help"),
        ("st", "status"),
        ("repa", "repair"),
        ("repo", "reports"),
        ("up", "update"),
        ("cl", "clear"),
    ] {
        assert_eq!(registry.complete(prefix).replacement, format!("{command} "));
        assert_eq!(
            registry.complete(&format!("/{prefix}")).replacement,
            format!("/{command} ")
        );
        assert_eq!(
            registry.complete(&format!("help {prefix}")).replacement,
            format!("help {command}")
        );
    }
    assert_eq!(
        registry.complete("").suggestions.len(),
        registry.all().len()
    );
    assert_eq!(
        registry.complete("nope ").suggestions,
        <[vrcr_watchdog::terminal::blocks::Item; 0]>::default()
    );
}

#[test]
fn registry_suggests_ghost_suffixes() {
    let registry = Registry::with_defaults();
    assert_eq!(registry.suggest("/repa"), "ir ");
    assert_eq!(registry.suggest("repo"), "rts ");
    assert_eq!(registry.suggest("re"), "");
    assert_eq!(registry.suggest("reports o"), "");
    assert_eq!(registry.suggest("HE"), "lp ");
    assert_eq!(registry.suggest("he"), "lp ");
    assert_eq!(registry.suggest("help "), "");
    assert_eq!(registry.suggest("update be"), "ta");
    assert_eq!(registry.suggest(""), "");
}

#[test]
fn registry_suggests_nearest_commands() {
    let registry = Registry::with_defaults();
    let near: Vec<String> = registry
        .nearest("stauts", 3)
        .into_iter()
        .map(|item| item.text)
        .collect();
    assert_eq!(near[0], "status");
    assert_eq!(
        registry.nearest("zzzzzzzzzz", 3),
        <[vrcr_watchdog::terminal::blocks::Item; 0]>::default()
    );
    assert_eq!(
        registry.nearest("", 3),
        <[vrcr_watchdog::terminal::blocks::Item; 0]>::default()
    );
    assert_eq!(edit_distance("kitten", "sitting"), 3);
    assert_eq!(edit_distance("", "abc"), 3);
}

#[test]
fn typing_help_echoes_and_lists_every_command() {
    let harness = harness();
    harness.run("help");
    let output = harness.output.text();
    assert!(output.contains("vrcr> help\n"));
    assert!(output.lines().any(|line| line == "commands"));
    let names: Vec<_> = output
        .lines()
        .filter_map(|line| {
            line.trim_start()
                .strip_prefix("- ")?
                .split_whitespace()
                .next()
        })
        .collect();
    assert_eq!(
        names,
        ["help", "status", "repair", "update", "reports", "clear"]
    );
    assert!(output.contains("See or change whether error reports are sent to help fix bugs."));
    assert!(output.contains("Ask Windows again for permission to play videos in public worlds."));
    assert!(output.contains("Press Tab to complete a command or type help <command> for details."));
    assert!(output.contains("To uninstall, run vrcresolver.Uninstaller.exe from this folder."));
}

#[test]
fn help_for_one_command_and_unknown_commands() {
    let harness = harness();
    harness.run("help update");
    let output = harness.output.text();
    assert!(output.contains("update beta"));
    assert!(output.contains("Switch to beta releases and check now."));
    assert!(output.contains("update stable"));
    assert!(output.contains("Switch to stable releases and check now."));
    harness.run("help repair");
    assert!(
        harness
            .output
            .text()
            .contains("Ask Windows again for permission to play videos in public worlds.")
    );
    harness.run("stauts");
    let output = harness.output.text();
    assert!(output.contains("  unknown command: stauts"));
    assert!(output.lines().any(|line| line == "matches"));
    harness.run("zzzzzzzzzz");
    assert!(
        harness
            .output
            .text()
            .contains("type help for the full list.")
    );
}

#[test]
fn repair_starts_without_arguments() {
    let harness = harness();
    harness.run("repair");
    assert_eq!(harness.repairs.load(Ordering::SeqCst), 1);
}

#[test]
fn tab_completes_and_right_accepts_the_ghost() {
    let harness = harness();
    harness.typed("up");
    assert_eq!(harness.core.ghost(), "date ");
    harness.core.handle_key(Key::Right);
    assert_eq!(harness.core.input_text(), "update ");
    harness.core.handle_key(Key::Tab);
    assert_eq!(harness.core.input_text(), "update ");
    assert!(harness.output.text().contains("vrcr> update \nmatches"));
    harness.typed("b");
    harness.core.handle_key(Key::Tab);
    assert_eq!(harness.core.input_text(), "update beta");
}

#[test]
fn up_arrow_recalls_submitted_commands() {
    let harness = harness();
    harness.run("status");
    harness.core.handle_key(Key::Up);
    assert_eq!(harness.core.input_text(), "status");
    harness.core.handle_key(Key::Down);
    assert_eq!(harness.core.input_text(), "");
    harness.core.handle_key(Key::Enter);
    assert_eq!(
        HistoryStore::new(&harness._dir.path().join("terminal")).load_history(),
        ["status"]
    );
}

#[test]
fn ctrl_c_cancels_input_with_a_warning() {
    let harness = harness();
    harness.typed("abc");
    harness.core.handle_key(Key::CtrlC);
    assert_eq!(harness.core.input_text(), "");
    assert!(harness.output.text().contains("input cancelled."));
}

#[test]
fn key_decoder_maps_keys_ctrl_and_surrogates() {
    let event = |vk: u16, character: u16, ctrl: bool| KeyEvent {
        vk,
        character,
        ctrl,
    };
    let mut key_decoder = KeyDecoder::default();
    assert_eq!(key_decoder.decode(event(0x0D, 13, false)), Key::Enter);
    assert_eq!(key_decoder.decode(event(0x0D, 13, true)), Key::Enter);
    assert_eq!(key_decoder.decode(event(0x55, 0x15, true)), Key::CtrlU);
    assert_eq!(key_decoder.decode(event(0x41, 0x01, true)), Key::Ignored);
    assert_eq!(
        key_decoder.decode(event(0x51, u16::from(b'@'), true)),
        Key::Char('@')
    );
    assert_eq!(
        key_decoder.decode(event(0x41, u16::from(b'a'), false)),
        Key::Char('a')
    );
    assert_eq!(key_decoder.decode(event(0, 0xD83D, false)), Key::Ignored);
    assert_eq!(
        key_decoder.decode(event(0, 0xDE00, false)),
        Key::Char('\u{1F600}')
    );
    assert_eq!(key_decoder.decode(event(0, 0xDE00, false)), Key::Ignored);
    assert_eq!(key_decoder.decode(event(0x26, 0, false)), Key::Up);
}

#[test]
fn completion_palette_and_items_render() {
    let frames = blocks::completion_palette(&[Item::new("status", "Show status.")], 60, &ASCII);
    assert_eq!(frames[0].plain, "matches");
    assert!(frames[1].plain.starts_with("  - status"));
}

#[test]
fn removed_commands_have_no_completions() {
    let registry = Registry::with_defaults();
    for removed in [
        "settings",
        "logs",
        "quit",
        "exit",
        "history",
        "permissions",
        "tools",
        "diagnostics",
    ] {
        assert!(registry.get(removed).is_none(), "{removed}");
        assert_eq!(registry.complete(removed), Default::default(), "{removed}");
    }
}

#[test]
fn update_completes_beta_and_stable() {
    let registry = Registry::with_defaults();
    assert_eq!(registry.complete("update b").replacement, "update beta");
    assert_eq!(registry.complete("update ST").replacement, "update stable");
    let choices = registry.complete("update ").suggestions;
    assert_eq!(
        choices
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["beta", "stable"]
    );
    assert_eq!(registry.complete("update stable extra"), Default::default());
}

#[test]
fn update_switches_channel_and_checks_the_saved_choice() {
    let harness = harness();
    let load = || {
        Store::new(harness._dir.path().join("settings.json"), Box::new(|_| {}))
            .include_prereleases()
    };
    harness.run("update beta");
    assert!(harness.settings.include_prereleases());
    assert!(load());
    assert!(
        harness
            .output
            .text()
            .ends_with("  Checking for beta updates.\n")
    );
    harness.run("update");
    assert!(
        harness
            .output
            .text()
            .ends_with("  Checking for beta updates.\n")
    );
    harness.run("update stable");
    assert!(!harness.settings.include_prereleases());
    assert!(!load());
    assert!(
        harness
            .output
            .text()
            .ends_with("  Checking for stable updates.\n")
    );
    harness.run("update");
    assert!(
        harness
            .output
            .text()
            .ends_with("  Checking for stable updates.\n")
    );
    assert_eq!(harness.update_checks.load(Ordering::SeqCst), 4);
    harness.run("update nightly");
    assert!(
        harness
            .output
            .text()
            .ends_with("  Type update, update beta or update stable.\n")
    );
    assert!(!load());
    assert_eq!(harness.update_checks.load(Ordering::SeqCst), 4);
}

fn set_check_start(harness: &Harness, start: CheckStart) {
    *harness
        .update_start
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = start;
}

#[test]
fn update_reports_a_busy_check_an_open_window_or_a_running_install() {
    let harness = harness();
    for (start, reply) in [
        (CheckStart::Checking, "  Already checking for updates.\n"),
        (
            CheckStart::Prompting,
            "  The update window is already open.\n",
        ),
        (CheckStart::Installing, "  An update is already running.\n"),
    ] {
        set_check_start(&harness, start);
        harness.run("update");
        assert!(harness.output.text().ends_with(reply), "{start:?}");
        harness.run("update stable");
        assert!(harness.output.text().ends_with(reply), "{start:?}");
    }
    assert_eq!(harness.update_checks.load(Ordering::SeqCst), 6);
}

#[test]
fn switching_channel_while_busy_says_the_choice_was_saved() {
    let harness = harness();
    set_check_start(&harness, CheckStart::Checking);
    harness.run("update beta");
    assert!(harness.settings.include_prereleases());
    assert!(harness.output.text().ends_with(
        "  Switched to beta releases. Type update again when the current check finishes.\n"
    ));
    set_check_start(&harness, CheckStart::Prompting);
    harness.run("update stable");
    assert!(!harness.settings.include_prereleases());
    assert!(harness.output.text().ends_with(
        "  Switched to stable releases. Close the update window, then type update again.\n"
    ));
    set_check_start(&harness, CheckStart::Installing);
    harness.run("update beta");
    assert!(
        harness
            .output
            .text()
            .ends_with("  Switched to beta releases. An update is already running.\n")
    );
}

fn reopened_settings(harness: &Harness) -> Store {
    Store::new(harness._dir.path().join("settings.json"), Box::new(|_| {}))
}

#[test]
fn reports_shows_the_current_state_and_how_to_change_it() {
    let harness = harness();
    harness.run("reports");
    assert!(
        harness
            .output
            .text()
            .ends_with("  Error reports are off. Type reports on to help fix bugs.\n")
    );
    harness.reports.set_enabled(true);
    harness.run("/reports");
    assert!(
        harness
            .output
            .text()
            .ends_with("  Error reports are on. Type reports off to stop sending them.\n")
    );
    assert!(harness.reports.is_enabled());
    assert!(!harness.settings.reports_prompted());
    assert!(!harness._dir.path().join("settings.json").exists());
}

#[test]
fn reports_on_and_off_save_the_choice_and_switch_reports_live() {
    let harness = harness();
    harness.run("reports on");
    assert!(harness.reports.is_enabled());
    assert!(
        harness
            .output
            .text()
            .ends_with("  Error reports are on. Type reports off to stop sending them.\n")
    );
    let saved = reopened_settings(&harness);
    assert!(saved.reports_enabled());
    assert!(saved.reports_prompted());
    harness.run("REPORTS  Off ");
    assert!(!harness.reports.is_enabled());
    assert!(
        harness
            .output
            .text()
            .ends_with("  Error reports are off. Type reports on to help fix bugs.\n")
    );
    let saved = reopened_settings(&harness);
    assert!(!saved.reports_enabled());
    assert!(saved.reports_prompted());
}

#[test]
fn reports_rejects_other_arguments_without_changing_anything() {
    let harness = harness();
    for arguments in ["reports maybe", "reports on off", "reports yes"] {
        harness.run(arguments);
        assert!(
            harness
                .output
                .text()
                .ends_with("  Type reports, reports on, or reports off.\n"),
            "{arguments}"
        );
    }
    assert!(!harness.reports.is_enabled());
    assert!(!harness.settings.reports_prompted());
    assert!(!harness._dir.path().join("settings.json").exists());
}

#[test]
fn reports_that_cannot_be_saved_still_apply_until_close() {
    let harness = harness();
    fs::create_dir(harness._dir.path().join("settings.json.new"))
        .unwrap_or_else(|error| panic!("{error}"));
    harness.run("reports on");
    assert!(harness.reports.is_enabled());
    assert!(!harness.settings.reports_prompted());
    assert!(harness.output.text().ends_with(
        "  Couldn't save your error reports choice. It applies until VRCResolver closes.\n"
    ));
}

#[test]
fn reports_completes_on_and_off() {
    let registry = Registry::with_defaults();
    assert_eq!(registry.complete("reports of").replacement, "reports off");
    assert_eq!(registry.complete("/reports ON").replacement, "/reports on");
    let choices = registry.complete("reports ").suggestions;
    assert_eq!(
        choices,
        [
            Item::new("on", "Send error reports to help fix bugs."),
            Item::new("off", "Stop sending error reports."),
        ]
    );
    assert_eq!(registry.complete("reports o").suggestions, choices);
    assert_eq!(registry.complete("reports on extra"), Default::default());
    assert_eq!(registry.complete("reports x"), Default::default());
}

#[test]
fn help_for_reports_lists_its_options() {
    let harness = harness();
    harness.run("help reports");
    let output = harness.output.text();
    assert!(output.contains("See or change whether error reports are sent to help fix bugs."));
    assert!(output.lines().any(|line| line == "reports options"));
    assert!(output.contains("reports on"));
    assert!(output.contains("Send error reports to help fix bugs."));
    assert!(output.contains("reports off"));
    assert!(output.contains("Stop sending error reports."));
}
