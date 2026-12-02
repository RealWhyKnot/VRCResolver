use std::time::Duration;

use crate::common::{ManualClock, UNIX_2026_05_22, UNIX_2026_09_29};
use vrcr_shared::wire::Player;
use vrcr_watchdog::og_hint::{self, OgFallbackHint};

const FIRST_VIDEO: &str = "https://www.youtube.com/watch?v=abcdefghijk";
const SECOND_VIDEO: &str = "https://www.youtube.com/watch?v=defghijklmn";
const CDN4: &str = "https://live.cdn4.io/ttfcvr/index.m3u8";
const SECS: fn(u64) -> Duration = Duration::from_secs;
const MINS: fn(u64) -> Duration = |minutes| Duration::from_secs(minutes * 60);

fn hint(clock: &ManualClock) -> OgFallbackHint {
    OgFallbackHint::new(clock.now())
}

#[test]
fn should_prefer_og_defaults_false_when_source_never_failed() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    assert!(!hint(&clock).should_prefer_og(FIRST_VIDEO));
}

#[test]
fn first_failure_arms_a_five_minute_lease() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    assert_eq!(
        fallback_hint.record_load_failure(FIRST_VIDEO),
        Some(MINS(5))
    );
    assert!(fallback_hint.should_prefer_og(FIRST_VIDEO));
    clock.advance(MINS(5) - SECS(1));
    assert!(fallback_hint.should_prefer_og(FIRST_VIDEO));
    clock.advance(SECS(2));
    assert!(!fallback_hint.should_prefer_og(FIRST_VIDEO));
    assert_eq!(fallback_hint.live_entry_count(), 0);
}

#[test]
fn repeated_failures_escalate_to_fifteen_then_thirty_minutes() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    assert_eq!(fallback_hint.record_load_failure(CDN4), Some(MINS(5)));
    clock.advance(MINS(6));
    assert_eq!(fallback_hint.record_load_failure(CDN4), Some(MINS(15)));
    clock.advance(MINS(16));
    assert_eq!(fallback_hint.record_load_failure(CDN4), Some(MINS(30)));
    clock.advance(MINS(31));
    assert_eq!(fallback_hint.record_load_failure(CDN4), Some(MINS(30)));
    assert_eq!(fallback_hint.strikes(CDN4), 4);
    clock.advance(MINS(29));
    assert!(fallback_hint.should_prefer_og(CDN4));
}

#[test]
fn signals_for_one_failed_play_count_as_a_single_strike() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    fallback_hint.record_load_failure(CDN4);
    clock.advance(SECS(5));
    assert_eq!(fallback_hint.record_load_failure(CDN4), Some(MINS(5)));
    clock.advance(SECS(20));
    assert_eq!(fallback_hint.record_load_failure(CDN4), Some(MINS(5)));
    assert_eq!(fallback_hint.strikes(CDN4), 1);
}

#[test]
fn strikes_are_forgotten_after_two_quiet_hours() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    fallback_hint.record_load_failure(FIRST_VIDEO);
    clock.advance(MINS(10));
    fallback_hint.record_load_failure(FIRST_VIDEO);
    clock.advance(og_hint::STRIKE_MEMORY + SECS(1));
    assert_eq!(
        fallback_hint.record_load_failure(FIRST_VIDEO),
        Some(MINS(5))
    );
    assert_eq!(fallback_hint.strikes(FIRST_VIDEO), 1);
}

#[test]
fn record_load_failure_is_keyed_by_normalized_source_url() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    fallback_hint.record_load_failure("https://youtu.be/abcdefghijk?si=tracking123");
    assert!(fallback_hint.should_prefer_og(FIRST_VIDEO));
    assert!(fallback_hint.should_prefer_og("https://WWW.YouTube.com/live/abcdefghijk"));
    assert!(
        fallback_hint.should_prefer_og("https://m.youtube.com/shorts/abcdefghijk?feature=share")
    );
    assert!(
        fallback_hint
            .should_prefer_og("https://www.youtube.com/watch?v=abcdefghijk&utm_source=x&fbclid=y")
    );
    assert!(!fallback_hint.should_prefer_og(SECOND_VIDEO));
    fallback_hint.record_load_failure("HTTPS://Live.CDN4.io/ttfcvr/index.m3u8#frag");
    assert!(fallback_hint.should_prefer_og(CDN4));
    assert!(!fallback_hint.should_prefer_og("https://live.cdn4.io/other/index.m3u8"));
}

#[test]
fn meaningful_query_parameters_keep_sources_apart() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    fallback_hint.record_load_failure("https://example.com/play?id=1&utm_medium=a");
    assert!(fallback_hint.should_prefer_og("https://example.com/play?id=1"));
    assert!(!fallback_hint.should_prefer_og("https://example.com/play?id=2"));
}

#[test]
fn try_clear_removes_active_entry_and_resets_strikes() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    fallback_hint.record_load_failure(FIRST_VIDEO);
    clock.advance(MINS(6));
    fallback_hint.record_load_failure(FIRST_VIDEO);
    assert!(fallback_hint.try_clear("https://youtu.be/abcdefghijk"));
    assert!(!fallback_hint.should_prefer_og(FIRST_VIDEO));
    assert!(!fallback_hint.try_clear(FIRST_VIDEO));
    assert_eq!(
        fallback_hint.record_load_failure(FIRST_VIDEO),
        Some(MINS(5))
    );
}

#[test]
fn record_load_failure_with_empty_url_is_a_no_op() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    assert_eq!(fallback_hint.record_load_failure(""), None);
    assert_eq!(fallback_hint.live_entry_count(), 0);
    assert!(!fallback_hint.should_prefer_og(""));
}

#[test]
fn og_block_is_scoped_to_one_normalized_url() {
    let clock = ManualClock::utc(UNIX_2026_09_29);
    let fallback_hint = hint(&clock);
    assert!(fallback_hint.record_og_blocked("https://youtu.be/abcdefghijk"));
    assert!(fallback_hint.is_og_blocked(FIRST_VIDEO));
    assert!(!fallback_hint.is_og_blocked(SECOND_VIDEO));
    assert!(!fallback_hint.is_og_blocked("https://music.youtube.com/watch?v=ghijklmnopq"));
    assert!(!fallback_hint.is_og_blocked("https://soundcloud.com/a/b"));
}

#[test]
fn blocked_and_hinted_source_prefers_our_resolver() {
    let clock = ManualClock::utc(UNIX_2026_09_29);
    let fallback_hint = hint(&clock);
    fallback_hint.record_load_failure(FIRST_VIDEO);
    fallback_hint.record_load_failure(SECOND_VIDEO);
    assert!(fallback_hint.should_prefer_og(FIRST_VIDEO));
    fallback_hint.record_og_blocked("https://youtu.be/abcdefghijk");
    assert!(!fallback_hint.should_prefer_og(FIRST_VIDEO));
    assert!(fallback_hint.should_prefer_og(SECOND_VIDEO));
    assert_eq!(fallback_hint.strikes(FIRST_VIDEO), 1);
    clock.advance(og_hint::OG_BLOCKED_TTL + SECS(1));
    assert!(!fallback_hint.is_og_blocked(FIRST_VIDEO));
}

#[test]
fn hint_armed_after_an_og_block_still_defers_to_our_resolver() {
    let clock = ManualClock::utc(UNIX_2026_09_29);
    let fallback_hint = hint(&clock);
    fallback_hint.record_og_blocked(FIRST_VIDEO);
    assert_eq!(
        fallback_hint.record_load_failure(FIRST_VIDEO),
        Some(MINS(5))
    );
    assert!(!fallback_hint.should_prefer_og(FIRST_VIDEO));
    assert!(fallback_hint.remaining(FIRST_VIDEO).is_some());
}

#[test]
fn record_og_blocked_reports_only_the_first_block_and_refreshes_expiry() {
    let clock = ManualClock::utc(UNIX_2026_09_29);
    let fallback_hint = hint(&clock);
    assert!(fallback_hint.record_og_blocked("https://youtu.be/abcdefghijk"));
    clock.advance(og_hint::OG_BLOCKED_TTL - SECS(60));
    assert!(!fallback_hint.record_og_blocked(FIRST_VIDEO));
    clock.advance(SECS(120));
    assert!(fallback_hint.is_og_blocked("https://youtu.be/abcdefghijk"));
}

#[test]
fn record_og_blocked_ignores_urls_without_a_host() {
    for url in ["", "not a url", "file:///C:/video.mp4"] {
        let fallback_hint = OgFallbackHint::default();
        assert!(!fallback_hint.record_og_blocked(url), "{url}");
        assert!(!fallback_hint.is_og_blocked(url), "{url}");
    }
}

#[test]
fn leases_follow_the_strike_count() {
    assert_eq!(og_hint::lease_for(0), MINS(5));
    assert_eq!(og_hint::lease_for(1), MINS(5));
    assert_eq!(og_hint::lease_for(2), MINS(15));
    assert_eq!(og_hint::lease_for(3), MINS(30));
    assert_eq!(og_hint::lease_for(9), MINS(30));
}

#[test]
fn hint_map_stays_bounded() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    for index in 0..(og_hint::MAX_ENTRIES + 50) {
        fallback_hint.record_load_failure(&format!("https://example.com/v{index}.mp4"));
        clock.advance(SECS(1));
    }
    assert!(fallback_hint.live_entry_count() <= og_hint::MAX_ENTRIES);
    assert!(fallback_hint.should_prefer_og(&format!(
        "https://example.com/v{}.mp4",
        og_hint::MAX_ENTRIES + 49
    )));
}

#[test]
fn a_non_avpro_rejection_tries_unity_before_native() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    assert!(!fallback_hint.prefers_unity(FIRST_VIDEO));
    assert_eq!(
        fallback_hint.record_non_avpro_rejection(FIRST_VIDEO),
        og_hint::Rejection::TryUnity
    );
    assert!(fallback_hint.prefers_unity(FIRST_VIDEO));
    assert!(!fallback_hint.should_prefer_og(FIRST_VIDEO));
    assert_eq!(
        fallback_hint.record_non_avpro_rejection(FIRST_VIDEO),
        og_hint::Rejection::TryUnity
    );
    assert!(!fallback_hint.prefers_unity(SECOND_VIDEO));
    fallback_hint.unity_served(FIRST_VIDEO, "https://media.example/abc.mp4");
    assert_eq!(
        fallback_hint.record_non_avpro_rejection(FIRST_VIDEO),
        og_hint::Rejection::Native(Some(MINS(5)))
    );
    assert!(fallback_hint.should_prefer_og(FIRST_VIDEO));
    assert_eq!(fallback_hint.strikes(FIRST_VIDEO), 1);
}

#[test]
fn the_unity_route_expires() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    assert_eq!(
        fallback_hint.record_non_avpro_rejection(FIRST_VIDEO),
        og_hint::Rejection::TryUnity
    );
    clock.advance(og_hint::UNITY_ROUTE_TTL - SECS(1));
    assert!(fallback_hint.prefers_unity(FIRST_VIDEO));
    clock.advance(SECS(2));
    assert!(!fallback_hint.prefers_unity(FIRST_VIDEO));
    assert_eq!(
        fallback_hint.record_non_avpro_rejection(" "),
        og_hint::Rejection::Native(None)
    );
}

#[test]
fn a_rejection_for_a_unity_served_source_goes_native_without_a_detour() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    fallback_hint.unity_served(SECOND_VIDEO, "https://media.example/def.mp4");
    assert!(!fallback_hint.prefers_unity(SECOND_VIDEO));
    assert_eq!(
        fallback_hint.record_non_avpro_rejection(SECOND_VIDEO),
        og_hint::Rejection::Native(Some(MINS(5)))
    );
}

#[test]
fn a_mid_play_failure_keeps_the_gateway_failure_excuse() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    assert_eq!(fallback_hint.record_gateway_failure(FIRST_VIDEO), None);
    assert_eq!(fallback_hint.record_mid_play_failure(FIRST_VIDEO), None);
    assert_eq!(fallback_hint.record_load_failure(FIRST_VIDEO), None);
    assert!(!fallback_hint.should_prefer_og(FIRST_VIDEO));
    assert_eq!(
        fallback_hint.record_load_failure(FIRST_VIDEO),
        Some(MINS(5))
    );
}

fn reject_screen(fallback_hint: &OgFallbackHint, source: &str, format: &str, request_id: &str) {
    fallback_hint.note_request(source, Player::AvPro, Some(format), request_id);
    assert_eq!(
        fallback_hint.record_non_avpro_rejection(source),
        og_hint::Rejection::TryUnity
    );
}

#[test]
fn clearing_without_a_request_removes_every_unity_route_for_the_source() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    reject_screen(&fallback_hint, FIRST_VIDEO, "720", "first-720");
    reject_screen(&fallback_hint, FIRST_VIDEO, "1080", "first-1080");
    reject_screen(&fallback_hint, SECOND_VIDEO, "720", "second-720");
    assert!(fallback_hint.clear_unity_route(FIRST_VIDEO, None));
    assert!(!fallback_hint.prefers_unity(FIRST_VIDEO));
    assert!(!fallback_hint.prefers_unity_for(FIRST_VIDEO, Some("720")));
    assert!(!fallback_hint.prefers_unity_for(FIRST_VIDEO, Some("1080")));
    assert!(fallback_hint.prefers_unity_for(SECOND_VIDEO, Some("720")));
    assert!(!fallback_hint.clear_unity_route(FIRST_VIDEO, None));
}

#[test]
fn clearing_for_a_request_removes_only_that_screens_route() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    reject_screen(&fallback_hint, FIRST_VIDEO, "720", "first-720");
    reject_screen(&fallback_hint, FIRST_VIDEO, "1080", "first-1080");
    assert!(fallback_hint.clear_unity_route(FIRST_VIDEO, Some("first-720")));
    assert!(!fallback_hint.prefers_unity_for(FIRST_VIDEO, Some("720")));
    assert!(fallback_hint.prefers_unity_for(FIRST_VIDEO, Some("1080")));
    assert!(!fallback_hint.clear_unity_route(FIRST_VIDEO, Some("first-720")));
    assert!(!fallback_hint.clear_unity_route(SECOND_VIDEO, Some("first-1080")));
    assert!(fallback_hint.prefers_unity_for(FIRST_VIDEO, Some("1080")));
}

#[test]
fn clearing_an_expired_route_reports_nothing_was_cleared() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    reject_screen(&fallback_hint, FIRST_VIDEO, "720", "first-720");
    clock.advance(og_hint::UNITY_ROUTE_TTL + SECS(1));
    assert!(!fallback_hint.clear_unity_route(FIRST_VIDEO, None));
}

#[test]
fn clearing_with_an_unknown_request_id_keeps_other_formatted_screens_isolated() {
    let clock = ManualClock::utc(UNIX_2026_05_22);
    let fallback_hint = hint(&clock);
    reject_screen(&fallback_hint, FIRST_VIDEO, "720", "first-720");
    assert!(!fallback_hint.clear_unity_route(FIRST_VIDEO, Some("evicted-request")));
    assert!(fallback_hint.prefers_unity_for(FIRST_VIDEO, Some("720")));
}
