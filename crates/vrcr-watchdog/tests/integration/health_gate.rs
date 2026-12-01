use std::time::Duration;

use crate::common::{ManualClock, UNIX_2026_08_21};
use vrcr_shared::budget::retry;
use vrcr_shared::wire::og_reason;
use vrcr_watchdog::health::{self, HealthGate, Transition};

const FIRST_VIDEO: &str = "https://www.youtube.com/watch?v=abcdefghijk";
const SECOND_VIDEO: &str = "https://www.youtube.com/watch?v=defghijklmn";
const CDN4: &str = "https://live.cdn4.io/ttfcvr/index.m3u8";
const SECS: fn(u64) -> Duration = Duration::from_secs;

const COOLDOWN: Duration = Duration::from_secs(30);
const VERDICT: Duration = Duration::from_secs(25);

fn gate() -> (ManualClock, HealthGate) {
    let clock = ManualClock::utc(UNIX_2026_08_21);
    let health_gate = HealthGate::new(COOLDOWN, VERDICT, clock.now());
    (clock, health_gate)
}

fn open(health_gate: &HealthGate) {
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: false,
            resolved: false,
        },
    );
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: false,
            resolved: false,
        },
    );
    assert_eq!(
        health_gate.record_resolve_outcome(
            FIRST_VIDEO,
            vrcr_watchdog::health::ResolveOutcome {
                healthy: false,
                resolved: false
            }
        ),
        Transition::Opened
    );
}

fn short(health_gate: &HealthGate, connected: bool) -> bool {
    health_gate.should_short_circuit(connected, FIRST_VIDEO).0
}

fn past_cooldown(clock: &ManualClock) {
    clock.advance(COOLDOWN + SECS(1));
}

#[test]
fn opens_on_third_consecutive_resolve_failure() {
    let (_, health_gate) = gate();
    assert_eq!(
        health_gate.record_resolve_outcome(
            FIRST_VIDEO,
            vrcr_watchdog::health::ResolveOutcome {
                healthy: false,
                resolved: false
            }
        ),
        Transition::None
    );
    assert_eq!(
        health_gate.record_resolve_outcome(
            FIRST_VIDEO,
            vrcr_watchdog::health::ResolveOutcome {
                healthy: false,
                resolved: false
            }
        ),
        Transition::None
    );
    assert!(!short(&health_gate, true));
    assert_eq!(
        health_gate.record_resolve_outcome(
            FIRST_VIDEO,
            vrcr_watchdog::health::ResolveOutcome {
                healthy: false,
                resolved: false
            }
        ),
        Transition::Opened
    );
    assert!(short(&health_gate, true));
}

#[test]
fn healthy_verdict_resets_resolve_streak() {
    let (_, health_gate) = gate();
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: false,
            resolved: false,
        },
    );
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: false,
            resolved: false,
        },
    );
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: true,
            resolved: true,
        },
    );
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: false,
            resolved: false,
        },
    );
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: false,
            resolved: false,
        },
    );
    assert!(!short(&health_gate, true));
    assert_eq!(
        health_gate.record_resolve_outcome(
            FIRST_VIDEO,
            vrcr_watchdog::health::ResolveOutcome {
                healthy: false,
                resolved: false
            }
        ),
        Transition::Opened
    );
}

#[test]
fn no_probe_while_mesh_disconnected() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    past_cooldown(&clock);
    assert!(short(&health_gate, false));
    assert!(!short(&health_gate, true));
}

#[test]
fn cooldown_gates_the_probe_and_concurrent_calls_stay_short_circuited() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    assert!(short(&health_gate, true));
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    assert!(short(&health_gate, true));
}

#[test]
fn unhealthy_probe_reopens_with_fresh_cooldown() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    assert_eq!(
        health_gate.record_resolve_outcome(
            FIRST_VIDEO,
            vrcr_watchdog::health::ResolveOutcome {
                healthy: false,
                resolved: false
            }
        ),
        Transition::None
    );
    clock.advance(SECS(29));
    assert!(short(&health_gate, true));
    clock.advance(SECS(2));
    assert!(!short(&health_gate, true));
}

#[test]
fn healthy_fallback_probe_closes_immediately() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    assert_eq!(
        health_gate.record_resolve_outcome(
            FIRST_VIDEO,
            vrcr_watchdog::health::ResolveOutcome {
                healthy: true,
                resolved: false
            }
        ),
        Transition::Closed
    );
    assert!(!short(&health_gate, true));
}

#[test]
fn resolved_probe_waits_for_playback_confirmation() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    assert_eq!(
        health_gate.record_resolve_outcome(
            FIRST_VIDEO,
            vrcr_watchdog::health::ResolveOutcome {
                healthy: true,
                resolved: true
            }
        ),
        Transition::None
    );
    assert!(short(&health_gate, true));
    assert_eq!(health_gate.record_playback_confirmed(), Transition::Closed);
    assert!(!short(&health_gate, true));
}

#[test]
fn resolved_probe_playback_failure_reopens() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: true,
            resolved: true,
        },
    );
    assert_eq!(
        health_gate.record_playback_failure(FIRST_VIDEO),
        Transition::None
    );
    assert!(short(&health_gate, true));
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
}

#[test]
fn verdict_timeout_closes_the_gate() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: true,
            resolved: true,
        },
    );
    assert!(short(&health_gate, true));
    clock.advance(VERDICT + SECS(1));
    assert_eq!(
        health_gate.should_short_circuit(true, FIRST_VIDEO),
        (false, Transition::Closed)
    );
}

#[test]
fn playback_streak_opens_despite_healthy_resolves() {
    let (_, health_gate) = gate();
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: true,
            resolved: true,
        },
    );
    assert_eq!(
        health_gate.record_playback_failure(FIRST_VIDEO),
        Transition::None
    );
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: true,
            resolved: true,
        },
    );
    assert_eq!(
        health_gate.record_playback_failure(SECOND_VIDEO),
        Transition::None
    );
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: true,
            resolved: true,
        },
    );
    assert_eq!(
        health_gate.record_playback_failure(CDN4),
        Transition::Opened
    );
    assert!(short(&health_gate, true));
}

#[test]
fn confirmed_playback_resets_playback_streak() {
    let (_, health_gate) = gate();
    health_gate.record_playback_failure(FIRST_VIDEO);
    health_gate.record_playback_failure(SECOND_VIDEO);
    assert_eq!(health_gate.record_playback_confirmed(), Transition::None);
    health_gate.record_playback_failure(FIRST_VIDEO);
    health_gate.record_playback_failure(SECOND_VIDEO);
    assert!(!short(&health_gate, true));
    assert_eq!(
        health_gate.record_playback_failure(CDN4),
        Transition::Opened
    );
}

#[test]
fn one_video_failing_over_and_over_never_pauses_the_resolver() {
    let (clock, health_gate) = gate();
    for _ in 0..10 {
        assert_eq!(
            health_gate.record_playback_failure(FIRST_VIDEO),
            Transition::None
        );
        clock.advance(SECS(15));
    }
    assert!(!health_gate.should_short_circuit(true, FIRST_VIDEO).0);
    assert!(!health_gate.should_short_circuit(true, SECOND_VIDEO).0);
}

#[test]
fn the_same_video_under_another_link_form_counts_once() {
    let (_, health_gate) = gate();
    health_gate.record_playback_failure(FIRST_VIDEO);
    health_gate.record_playback_failure("https://youtu.be/abcdefghijk");
    assert_eq!(
        health_gate.record_playback_failure("https://www.youtube.com/watch?v=abcdefghijk&t=30"),
        Transition::None
    );
}

#[test]
fn failed_videos_spread_past_the_window_do_not_add_up() {
    let (clock, health_gate) = gate();
    health_gate.record_playback_failure(FIRST_VIDEO);
    health_gate.record_playback_failure(SECOND_VIDEO);
    clock.advance(health::PLAYBACK_FAILURE_WINDOW + SECS(1));
    assert_eq!(health_gate.record_playback_failure(CDN4), Transition::None);
    assert!(!short(&health_gate, true));
}

fn opened_by_playback(health_gate: &HealthGate) {
    health_gate.record_playback_failure(FIRST_VIDEO);
    health_gate.record_playback_failure(SECOND_VIDEO);
    assert_eq!(
        health_gate.record_playback_failure(CDN4),
        Transition::Opened
    );
}

const OTHER: &str = "https://www.youtube.com/watch?v=zzzzzzzzzzz";

#[test]
fn half_open_after_failed_plays_lets_other_videos_through() {
    let (clock, health_gate) = gate();
    opened_by_playback(&health_gate);
    assert!(health_gate.should_short_circuit(true, OTHER).0);
    past_cooldown(&clock);
    assert!(!health_gate.should_short_circuit(true, FIRST_VIDEO).0);
    assert!(health_gate.awaiting_probe_verdict(FIRST_VIDEO));
    assert!(!health_gate.should_short_circuit(true, OTHER).0);
    assert!(!health_gate.awaiting_probe_verdict(OTHER));
    assert!(health_gate.should_short_circuit(true, FIRST_VIDEO).0);
}

#[test]
fn other_videos_in_half_open_do_not_decide_the_probe() {
    let (clock, health_gate) = gate();
    opened_by_playback(&health_gate);
    past_cooldown(&clock);
    assert!(!health_gate.should_short_circuit(true, FIRST_VIDEO).0);
    assert_eq!(
        health_gate.record_resolve_outcome(
            OTHER,
            vrcr_watchdog::health::ResolveOutcome {
                healthy: false,
                resolved: false
            }
        ),
        Transition::None
    );
    assert_eq!(health_gate.record_playback_failure(OTHER), Transition::None);
    assert!(health_gate.awaiting_probe_verdict(FIRST_VIDEO));
    assert!(!health_gate.should_short_circuit(true, SECOND_VIDEO).0);
    assert_eq!(
        health_gate.record_playback_failure(FIRST_VIDEO),
        Transition::None
    );
    assert!(health_gate.should_short_circuit(true, SECOND_VIDEO).0);
}

#[test]
fn half_open_after_failed_resolves_still_holds_other_videos() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    past_cooldown(&clock);
    assert!(!health_gate.should_short_circuit(true, FIRST_VIDEO).0);
    assert!(health_gate.should_short_circuit(true, OTHER).0);
}

#[test]
fn confirmed_playback_closes_the_gate_during_cooldown() {
    let (_, health_gate) = gate();
    open(&health_gate);
    assert!(short(&health_gate, true));
    assert_eq!(health_gate.record_playback_confirmed(), Transition::Closed);
    assert!(!short(&health_gate, true));
}

#[test]
fn gate_reasons_are_not_retryable() {
    for reason in [
        og_reason::RESOLVER_UNHEALTHY,
        og_reason::RESOLVED_URL_REJECTED,
    ] {
        assert!(!retry::should_retry(Some(reason), 0, 20_000), "{reason}");
    }
}

#[test]
fn awaiting_probe_verdict_is_false_until_the_probe_is_admitted() {
    let (clock, health_gate) = gate();
    assert!(!health_gate.awaiting_probe_verdict(FIRST_VIDEO));
    open(&health_gate);
    assert!(!health_gate.awaiting_probe_verdict(FIRST_VIDEO));
    past_cooldown(&clock);
    assert!(!health_gate.awaiting_probe_verdict(FIRST_VIDEO));
    assert!(short(&health_gate, false));
    assert!(!health_gate.awaiting_probe_verdict(FIRST_VIDEO));
    assert!(!short(&health_gate, true));
    assert!(health_gate.awaiting_probe_verdict(FIRST_VIDEO));
}

#[test]
fn awaiting_probe_verdict_stays_true_until_playback_is_confirmed() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: true,
            resolved: true,
        },
    );
    assert!(health_gate.awaiting_probe_verdict(FIRST_VIDEO));
    health_gate.record_playback_confirmed();
    assert!(!health_gate.awaiting_probe_verdict(FIRST_VIDEO));
}

#[test]
fn awaiting_probe_verdict_ends_when_the_probe_outcome_arrives() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: false,
            resolved: false,
        },
    );
    assert!(!health_gate.awaiting_probe_verdict(FIRST_VIDEO));

    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    health_gate.record_resolve_outcome(
        FIRST_VIDEO,
        vrcr_watchdog::health::ResolveOutcome {
            healthy: true,
            resolved: false,
        },
    );
    assert!(!health_gate.awaiting_probe_verdict(FIRST_VIDEO));

    open(&health_gate);
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    health_gate.record_playback_failure(FIRST_VIDEO);
    assert!(!health_gate.awaiting_probe_verdict(FIRST_VIDEO));
}

#[test]
fn awaiting_probe_verdict_ends_when_the_verdict_timeout_lapses() {
    let (clock, health_gate) = gate();
    open(&health_gate);
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    clock.advance(VERDICT - SECS(1));
    assert!(health_gate.awaiting_probe_verdict(FIRST_VIDEO));
    clock.advance(SECS(1));
    assert!(!health_gate.awaiting_probe_verdict(FIRST_VIDEO));
}

#[test]
fn probe_that_never_reports_stops_blocking_after_verdict_timeout() {
    let (clock, health_gate) = gate();
    health_gate.record_playback_failure(FIRST_VIDEO);
    health_gate.record_playback_failure(SECOND_VIDEO);
    assert_eq!(
        health_gate.record_playback_failure(CDN4),
        Transition::Opened
    );
    past_cooldown(&clock);
    assert!(!short(&health_gate, true));
    assert!(short(&health_gate, true));
    clock.advance(VERDICT);
    assert_eq!(
        health_gate.should_short_circuit(true, FIRST_VIDEO),
        (false, Transition::Closed)
    );
}

#[test]
fn default_gate_constants_match_the_old_client() {
    assert_eq!(health::OPEN_THRESHOLD, 3);
    assert_eq!(health::DEFAULT_COOLDOWN, SECS(30));
    assert_eq!(health::DEFAULT_VERDICT_TIMEOUT, SECS(25));
}
