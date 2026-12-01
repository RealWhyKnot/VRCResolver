use super::*;

#[test]
fn panel_draws_a_box_and_colors_states() {
    let rows = vec![
        (
            "resolver".to_owned(),
            "online idle".to_owned(),
            "detail".to_owned(),
        ),
        ("mesh".to_owned(), "reconnecting".to_owned(), "x".to_owned()),
    ];
    let frames = blocks::panel("status", &rows, 80, &ASCII);
    assert!(frames[0].plain.starts_with("+ status -"));
    assert!(frames[0].plain.ends_with('+'));
    assert_eq!(frames[0].width(), 80);
    assert!(frames.iter().all(|frame| frame.width() == 80));
    assert_eq!(frames[1].runs[3].color, Color::Green);
    assert_eq!(frames[2].runs[3].color, Color::Yellow);
    let narrow = blocks::panel("status", &rows, 40, &ASCII);
    assert!(narrow[1].plain.contains("online idle  detail"));
}

#[test]
fn status_line_uses_full_runs_when_wide() {
    let active = Activity {
        relay_bytes: 2048,
        last_relay: Some(start_time()),
        ..Activity::default()
    };
    let bandwidth = Bandwidth {
        current: 1024,
        peak: 1024,
        history: vec![0, 512, 1024],
    };
    let frame = status::format(&active, &bandwidth, start_time(), &line("he", 140));
    assert!(
        frame
            .plain
            .starts_with("VRChat | serving 1.0 KB/s now 2.0 KB served")
    );
    assert!(frame.plain.ends_with(&format!("online  {PROMPT}he")));
    assert_eq!(frame.cursor, Some(frame.width()));
    assert!(frame.plain.contains("_=#"));
}

#[test]
fn status_line_degrades_to_a_fitted_plain_line() {
    let frame = status::format(
        &idle(),
        &no_bandwidth(),
        start_time(),
        &line("update stable with extra arguments", 40),
    );
    assert!(frame.width() <= 40);
    assert!(frame.plain.contains(PROMPT));
    assert!(frame.plain.ends_with("arguments"), "{}", frame.plain);
    assert_eq!(frame.runs.len(), 1);
    assert_eq!(frame.cursor, Some(frame.width()));
}

#[test]
fn command_help_keeps_names_and_descriptions_visible_at_all_widths() {
    let commands = [
        blocks::PaletteCommand {
            name: "repair",
            description: "Ask Windows again for permission to play videos in public worlds.",
        },
        blocks::PaletteCommand {
            name: "update beta",
            description: "Check for updates and include beta releases.",
        },
        blocks::PaletteCommand {
            name: "update stable",
            description: "Check for stable updates only.",
        },
    ];
    for width in 20..=180 {
        for glyphs in [&ASCII, &UNICODE] {
            let frames = blocks::command_palette("commands", &commands, width, glyphs);
            assert!(frames.iter().all(|frame| frame.width() <= width), "{width}");
            let output = frames
                .iter()
                .flat_map(|frame| frame.plain.split_whitespace())
                .collect::<Vec<_>>()
                .join(" ");
            for command in &commands {
                assert!(
                    output.contains(&format!("{} {}", command.name, command.description)),
                    "{width}: {output}"
                );
            }
        }
    }
}

#[test]
fn frame_gate_reuses_frames_and_ignores_the_spinner_when_still() {
    let mut gate = FrameGate::default();
    assert_eq!(gate.last_width(), None);
    let mut line_input = line("", 120);
    let first = gate.frame(&idle(), &no_bandwidth(), start_time(), &line_input);
    line_input.spinner = 7;
    let spun = gate.frame(
        &idle(),
        &no_bandwidth(),
        start_time() + Duration::from_secs(1),
        &line_input,
    );
    assert_eq!(first, spun);
    assert_eq!(gate.last_width(), Some(120));
    line_input.input = "x";
    let typed = gate.frame(&idle(), &no_bandwidth(), start_time(), &line_input);
    assert_ne!(first, typed);
}

#[test]
fn overlay_line_only_writes_changes_and_clears_its_width() {
    let mut output = Vec::new();
    let mut overlay = OverlayLine::default();
    let frame = Frame::plain("abc", Color::Gray);
    assert!(
        overlay
            .render_if_changed(&mut output, &frame, false)
            .unwrap_or_else(|error| panic!("{error}"))
    );
    assert!(
        !overlay
            .render_if_changed(&mut output, &frame, false)
            .unwrap_or_else(|error| panic!("{error}"))
    );
    overlay
        .clear(&mut output)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(String::from_utf8_lossy(&output), "abc\r   \r");
    assert!(!overlay.visible());

    let mut output = Vec::new();
    park_caret(&mut output, 0).unwrap_or_else(|error| panic!("{error}"));
    park_caret(&mut output, 12).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(String::from_utf8_lossy(&output), "\r\r\x1b[12C");

    let mut output = Vec::new();
    write_runs(&mut output, &[Run::new("a", Color::Green)], true)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(String::from_utf8_lossy(&output), "\x1b[92ma\x1b[0m");
}

#[test]
fn status_and_update_render() {
    let harness = harness_with(Some(100));
    harness.stats.record_relay_bytes(false, 4096, start_time());
    harness.run("status");
    let output = harness.output.text();
    assert!(output.contains("+ status "));
    assert!(output.contains("serving VRChat"));
    assert!(output.contains("4.0 KB served"));
    harness.run("update");
    assert!(
        harness
            .output
            .text()
            .ends_with("  Checking for stable updates.\n")
    );
    assert_eq!(
        harness
            .update_checks
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[test]
fn render_writes_the_status_line_through_the_overlay() {
    let harness = harness();
    let guard = harness.core.renderer().attach();
    harness.typed("he");
    let output = harness.output.text();
    assert!(output.contains("VRChat waiting 0 B served  resolver idle online  vrcr> help "));
    drop(guard);
    let before = harness.output.text().len();
    harness.core.renderer().render_overlay();
    assert_eq!(harness.output.text().len(), before);
}

#[test]
fn status_rows_describe_idle_and_disconnected_states() {
    let rows = status_rows(&idle(), &no_bandwidth(), false, start_time(), &ASCII);
    let find = |name: &str| {
        rows.iter()
            .find(|result| result.0 == name)
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(find("local video").1, "waiting");
    assert_eq!(find("local video").2, "0 B served total");
    assert_eq!(find("resolver").1, "reconnecting");
    assert_eq!(find("resolver").2, "no media pulled yet");
    assert_eq!(find("peak speed").1, "none yet");
    assert_eq!(find("resolves").2, "0 local video, 0 cache hits");
    assert_eq!(rows.len(), 6);
}

#[test]
fn terminal_ready_is_logged_without_an_extra_console_tip() {
    let harness = harness();
    harness.core.renderer().log_ready();
    assert_eq!(harness.output.text(), "");
    assert!(
        harness
            .output
            .logs()
            .contains("[terminal] Type help for commands.")
    );
}

#[test]
fn replies_are_plain_and_keep_all_log_levels() {
    let harness = harness();
    let renderer = harness.core.renderer();
    renderer.inform("Information.");
    renderer.success("Ready.");
    renderer.warn("Warning.");
    renderer.error("Error.");
    assert_eq!(
        harness.output.text(),
        "  Information.\n  Ready.\n  Warning.\n  Error.\n"
    );
    let log = harness.output.logs();
    for line in [
        "[terminal] Information.",
        "[terminal] Ready.",
        "[terminal][warn] Warning.",
        "[terminal][err] Error.",
    ] {
        assert!(log.contains(line), "{log}");
    }
    for command in ["help", "status", "update", "unknown-command"] {
        harness.run(command);
    }
    let text = harness.output.text();
    for old in ["[terminal]", "[warn]", "[err]", "* "] {
        assert!(!text.contains(old), "{text}");
    }
}

#[test]
fn command_replies_keep_warning_and_error_colors() {
    let harness = harness_styled(
        None,
        vrcr_shared::console::Style {
            color: true,
            unicode: false,
        },
    );
    let renderer = harness.core.renderer();
    renderer.inform("Information.");
    renderer.success("Ready.");
    renderer.warn("Warning.");
    renderer.error("Error.");
    let expected: String = [
        (Color::Gray, "Information."),
        (Color::White, "Ready."),
        (Color::Yellow, "Warning."),
        (Color::Red, "Error."),
    ]
    .into_iter()
    .map(|(color, text)| format!("{}  {}{text}\x1b[0m\n", Color::DarkGray.sgr(), color.sgr()))
    .collect();
    assert_eq!(harness.output.text(), expected);
    assert!(harness.output.logs().contains("[terminal][warn] Warning."));
    assert!(harness.output.logs().contains("[terminal][err] Error."));
}
