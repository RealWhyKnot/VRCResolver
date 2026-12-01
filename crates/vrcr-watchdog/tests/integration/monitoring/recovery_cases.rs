use super::*;
use vrcr_watchdog::emitted::{EmittedUrls, Origin};
use vrcr_watchdog::mesh::{Revocation, revocation};
use vrcr_watchdog::og_hint::{Rejection, UNITY_ROUTE_TTL};
use vrcr_watchdog::relay::retry::{RouteFailure, route_failure_handler};

fn emitted(rig: &Rig) -> Arc<EmittedUrls> {
    let emitted = Arc::new(EmittedUrls::new(rig.clock.now()));
    emitted.remember(PLAYBACK, &origin("req-1"));
    emitted
}

fn origin(request: &str) -> Origin {
    Origin {
        source_url: SOURCE.to_owned(),
        correlation_id: Some(request.to_owned()),
    }
}

fn watching(rig: &Rig, emitted: &Arc<EmittedUrls>) -> VrcLogMonitor {
    let mut dependencies = rig.dependencies(AudioCheck::new(AudioState::Ok, Some("Speakers")));
    dependencies.emitted = Some(Arc::clone(emitted));
    rig.monitor_with(dependencies)
}

fn hint(rig: &Rig) -> &OgFallbackHint {
    rig.hint.as_deref().unwrap_or_else(|| panic!("hint"))
}

fn cache(rig: &Rig) -> Arc<ResolveCache> {
    Arc::clone(rig.cache.as_ref().unwrap_or_else(|| panic!("cache")))
}

fn play_then_fail(rig: &Rig, monitor: &mut VrcLogMonitor, after: Duration) {
    rig.feed(monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(secs(2));
    rig.feed(monitor, "fwidth=1280 fheight=720\n");
    rig.clock.advance(after);
    rig.feed(monitor, "[AVProVideo] Error: Loading failed\n");
}

fn load_failures(rig: &Rig) -> usize {
    rig.sink
        .all()
        .iter()
        .filter(|file| file.1 == feedback::LOAD_FAILURE)
        .count()
}

fn relay_failed(rig: &Rig, reason: &str) {
    let handler = route_failure_handler(
        cache(rig),
        Arc::clone(rig.hint.as_ref().unwrap_or_else(|| panic!("hint"))),
        Arc::new(EmittedUrls::new(rig.clock.now())),
        rig.output.console(),
    );
    handler(&RouteFailure {
        source_url: Some(SOURCE.to_owned()),
        target_url: PLAYBACK.to_owned(),
        reason: reason.to_owned(),
    });
}

#[test]
fn a_failure_well_into_a_confirmed_play_re_resolves_instead_of_going_native() {
    let rig = Rig::new().with_cache().with_gate();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    rig.store(PLAYBACK);
    play_then_fail(&rig, &mut monitor, secs(90));
    assert_eq!(load_failures(&rig), 1);
    assert!(!hint(&rig).should_prefer_og(SOURCE));
    assert!(!rig.cached(PLAYBACK));
    assert!(!rig.gate_open());
    let text = rig.output.logs();
    assert!(text.contains("stage=mid_play"), "{text}");
    assert!(!text.contains("og_hint=armed"), "{text}");
}

#[test]
fn a_mid_play_retry_loop_falls_back_to_native_on_the_third_failure() {
    let rig = Rig::new().with_cache();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    for _ in 0..2 {
        play_then_fail(&rig, &mut monitor, secs(60));
        assert!(!hint(&rig).should_prefer_og(SOURCE));
        rig.clock.advance(secs(15));
    }
    play_then_fail(&rig, &mut monitor, secs(60));
    assert!(hint(&rig).should_prefer_og(SOURCE));
}

#[test]
fn a_failure_right_after_the_picture_appears_still_arms_native() {
    let rig = Rig::new().with_cache();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    play_then_fail(&rig, &mut monitor, secs(5));
    assert!(hint(&rig).should_prefer_og(SOURCE));
}

#[test]
fn an_open_time_failure_still_arms_native() {
    let rig = Rig::new().with_cache();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(secs(3));
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    assert!(hint(&rig).should_prefer_og(SOURCE));
    assert!(rig.output.logs().contains("og_hint=armed"));
}

#[test]
fn a_reopen_after_a_mid_play_failure_is_judged_as_a_fresh_open() {
    let rig = Rig::new().with_cache();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    play_then_fail(&rig, &mut monitor, secs(90));
    assert!(!hint(&rig).should_prefer_og(SOURCE));
    rig.clock.advance(secs(5));
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(secs(3));
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    assert!(hint(&rig).should_prefer_og(SOURCE));
}

#[test]
fn a_confirmed_play_clears_native_fallback_for_the_url() {
    let rig = Rig::new().with_cache();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    hint(&rig).record_load_failure(SOURCE);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1920 fheight=1080\n");
    assert!(!hint(&rig).should_prefer_og(SOURCE));
    assert_eq!(hint(&rig).strikes(SOURCE), 0);
}

#[test]
fn a_relay_gateway_error_retries_through_the_mesh() {
    for reason in ["http_502", "http_503", "http_504", "upstream_timeout"] {
        let rig = Rig::new().with_cache();
        rig.store(PLAYBACK);
        relay_failed(&rig, reason);
        assert!(!hint(&rig).should_prefer_og(SOURCE), "{reason}");
        assert!(!rig.cached(PLAYBACK), "{reason}");
        assert!(rig.output.logs().contains("og_hint=retry"), "{reason}");
    }
}

#[test]
fn the_players_echo_of_a_relay_gateway_error_does_not_arm_native() {
    let rig = Rig::new().with_cache();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(secs(1));
    relay_failed(&rig, "http_503");
    rig.clock.advance(ms(600));
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    assert_eq!(load_failures(&rig), 1);
    assert!(!hint(&rig).should_prefer_og(SOURCE));
}

#[test]
fn repeated_relay_gateway_errors_fall_back_to_native_on_the_third() {
    let rig = Rig::new().with_cache();
    relay_failed(&rig, "http_502");
    rig.clock.advance(secs(20));
    relay_failed(&rig, "http_502");
    assert!(!hint(&rig).should_prefer_og(SOURCE));
    rig.clock.advance(secs(20));
    relay_failed(&rig, "http_502");
    assert!(hint(&rig).should_prefer_og(SOURCE));
}

#[test]
fn a_relay_refusal_still_arms_native_at_once() {
    let rig = Rig::new().with_cache();
    relay_failed(&rig, "http_403");
    assert!(hint(&rig).should_prefer_og(SOURCE));
}

fn revoke(rig: &Rig, emitted: &Arc<EmittedUrls>, request: &str) {
    let handler = revocation::handler(
        cache(rig),
        Arc::clone(rig.hint.as_ref().unwrap_or_else(|| panic!("hint"))),
        Arc::clone(emitted),
        rig.output.console(),
    );
    handler(&Revocation {
        request_id: request.to_owned(),
        correlation_id: None,
        url: None,
        reason: Some("upstream_gone".to_owned()),
    });
}

#[test]
fn revoking_an_old_play_does_not_arm_native_while_a_newer_play_works() {
    let rig = Rig::new().with_cache();
    let emitted = emitted(&rig);
    emitted.remember_id("req-old", &origin("req-old"));
    rig.clock.advance(secs(30));
    let mut monitor = watching(&rig, &emitted);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    rig.clock.advance(secs(30));
    revoke(&rig, &emitted, "req-old");
    assert!(!hint(&rig).should_prefer_og(SOURCE));
    assert!(rig.output.logs().contains("played_since=true"));
}

#[test]
fn revoking_a_link_that_never_played_still_arms_native() {
    let rig = Rig::new().with_cache();
    let emitted = emitted(&rig);
    emitted.remember_id("req-new", &origin("req-new"));
    rig.clock.advance(secs(5));
    revoke(&rig, &emitted, "req-new");
    assert!(hint(&rig).should_prefer_og(SOURCE));
}

#[test]
fn revoking_a_link_issued_after_the_last_good_play_still_arms_native() {
    let rig = Rig::new().with_cache();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    rig.clock.advance(secs(60));
    emitted.remember_id("req-later", &origin("req-later"));
    rig.clock.advance(secs(5));
    revoke(&rig, &emitted, "req-later");
    assert!(hint(&rig).should_prefer_og(SOURCE));
}

fn fail_at_open(rig: &Rig, monitor: &mut VrcLogMonitor, playback: &str) {
    rig.feed(monitor, &format!("[AVProVideo] Opening {playback}\n"));
    rig.clock.advance(secs(3));
    rig.feed(monitor, "[AVProVideo] Error: Loading failed\n");
    rig.clock.advance(secs(12));
}

#[test]
fn one_video_failing_over_and_over_does_not_pause_the_resolver() {
    let rig = Rig::new().with_cache().with_gate();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    for _ in 0..10 {
        fail_at_open(&rig, &mut monitor, PLAYBACK);
    }
    assert_eq!(load_failures(&rig), 10);
    assert!(!rig.gate_open());
    assert!(!rig.output.logs().contains("resolver paused"));
}

#[test]
fn three_different_videos_failing_still_pause_the_resolver() {
    let rig = Rig::new().with_cache().with_gate();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    for count in 1..=3 {
        let playback = format!("{PLAYBACK}{count}");
        emitted.remember(
            &playback,
            &Origin {
                source_url: format!("https://virtualfilm.institute/watch?v=clip{count}"),
                correlation_id: Some(format!("req-{count}")),
            },
        );
        fail_at_open(&rig, &mut monitor, &playback);
    }
    assert!(rig.gate_open());
    assert!(
        rig.output
            .logs()
            .contains("resolver paused -- 3 different videos failed to play")
    );
}

#[test]
fn an_avpro_failure_arms_native_without_touching_the_unity_route() {
    let rig = Rig::new().with_cache().with_gate();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    assert_eq!(
        hint(&rig).record_non_avpro_rejection(SOURCE),
        Rejection::TryUnity
    );
    rig.clock.advance(UNITY_ROUTE_TTL - secs(20));
    fail_at_open(&rig, &mut monitor, PLAYBACK);
    assert!(hint(&rig).should_prefer_og(SOURCE));
    assert!(hint(&rig).prefers_unity(SOURCE));
    rig.clock.advance(secs(6));
    assert!(!hint(&rig).prefers_unity(SOURCE));
    assert!(hint(&rig).should_prefer_og(SOURCE));
}

#[test]
fn an_avpro_failure_on_a_link_no_player_rejected_does_not_route_it_as_unity() {
    let rig = Rig::new().with_cache().with_gate();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    fail_at_open(&rig, &mut monitor, PLAYBACK);
    assert!(hint(&rig).should_prefer_og(SOURCE));
    assert!(!hint(&rig).prefers_unity(SOURCE));
}

#[test]
fn a_confirmed_avpro_play_clears_the_unity_route_and_the_native_hint() {
    let rig = Rig::new().with_cache().with_gate();
    let emitted = emitted(&rig);
    let mut monitor = watching(&rig, &emitted);
    hint(&rig).record_non_avpro_rejection(SOURCE);
    fail_at_open(&rig, &mut monitor, PLAYBACK);
    rig.feed(&mut monitor, &format!("[AVProVideo] Opening {PLAYBACK}\n"));
    rig.clock.advance(secs(2));
    rig.feed(&mut monitor, "fwidth=1280 fheight=720\n");
    assert!(!hint(&rig).should_prefer_og(SOURCE));
    assert!(!hint(&rig).prefers_unity(SOURCE));
    rig.clock.advance(secs(90));
    rig.feed(&mut monitor, "[AVProVideo] Error: Loading failed\n");
    assert!(!hint(&rig).should_prefer_og(SOURCE));
    assert!(!hint(&rig).prefers_unity(SOURCE));
}
