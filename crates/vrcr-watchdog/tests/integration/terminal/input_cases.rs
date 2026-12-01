use super::*;

#[test]
fn fast_refresh_needs_motion_and_recent_traffic() {
    let active = Activity {
        last_relay: Some(start_time() - Duration::from_secs(1)),
        ..Activity::default()
    };
    assert!(text::fast_refresh(&active, start_time(), true));
    assert!(!text::fast_refresh(&active, start_time(), false));
    assert!(!text::fast_refresh(&idle(), start_time(), true));
    let stale = Activity {
        last_relay: Some(start_time() - Duration::from_secs(3)),
        ..Activity::default()
    };
    assert!(!text::fast_refresh(&stale, start_time(), true));
}

#[test]
fn input_buffer_edits_at_the_cursor() {
    let mut input_buffer = InputBuffer::new(Vec::new());
    for character in "helo".chars() {
        input_buffer.append(character);
    }
    input_buffer.move_left();
    input_buffer.append('l');
    assert_eq!(input_buffer.text(), "hello");
    assert_eq!(input_buffer.cursor(), 4);
    input_buffer.move_home();
    input_buffer.delete();
    assert_eq!(input_buffer.text(), "ello");
    input_buffer.move_end();
    input_buffer.backspace();
    assert_eq!(input_buffer.text(), "ell");
    assert!(input_buffer.at_end());
    assert_eq!(input_buffer.take(), "ell");
    assert_eq!(input_buffer.text(), "");
}

#[test]
fn input_buffer_caps_length_and_walks_history() {
    let mut input_buffer =
        InputBuffer::new(vec!["one".to_owned(), " ".to_owned(), "two".to_owned()]);
    input_buffer.previous_history();
    assert_eq!(input_buffer.text(), "two");
    input_buffer.previous_history();
    assert_eq!(input_buffer.text(), "one");
    input_buffer.previous_history();
    assert_eq!(input_buffer.text(), "one");
    input_buffer.next_history();
    assert_eq!(input_buffer.text(), "two");
    input_buffer.next_history();
    assert_eq!(input_buffer.text(), "");
    input_buffer.remember("two");
    input_buffer.previous_history();
    input_buffer.previous_history();
    assert_eq!(input_buffer.text(), "one");

    let long: String = std::iter::repeat_n('x', MAX_INPUT_CHARS + 10)
        .chain(['y'])
        .collect();
    input_buffer.set(&long);
    assert_eq!(input_buffer.text().chars().count(), MAX_INPUT_CHARS);
    assert!(input_buffer.text().ends_with('y'));
}

#[test]
fn interactive_and_animation_gates_follow_the_environment() {
    assert!(interactive_allowed(
        vrcr_watchdog::terminal::interactive::OutputSupport {
            input_is_terminal: true,
            output_supported: true
        },
        None
    ));
    assert!(!interactive_allowed(
        vrcr_watchdog::terminal::interactive::OutputSupport {
            input_is_terminal: true,
            output_supported: false
        },
        None
    ));
    assert!(!interactive_allowed(
        vrcr_watchdog::terminal::interactive::OutputSupport {
            input_is_terminal: true,
            output_supported: true
        },
        Some("TRUE")
    ));
    assert!(interactive_allowed(
        vrcr_watchdog::terminal::interactive::OutputSupport {
            input_is_terminal: true,
            output_supported: true
        },
        Some("0")
    ));
    assert!(animations_allowed(
        vrcr_watchdog::terminal::interactive::OutputSupport {
            input_is_terminal: true,
            output_supported: true
        },
        None
    ));
    assert!(!animations_allowed(
        vrcr_watchdog::terminal::interactive::OutputSupport {
            input_is_terminal: true,
            output_supported: false
        },
        None
    ));
    assert!(!animations_allowed(
        vrcr_watchdog::terminal::interactive::OutputSupport {
            input_is_terminal: true,
            output_supported: true
        },
        Some("1")
    ));
}
