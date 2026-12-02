use std::borrow::Cow;

use vrcr_shared::budget::retry;
use vrcr_shared::profile;
use vrcr_shared::wire::{self, Player, ResolveRequest, action, fallback, og_reason};

fn arguments(items: &[&str]) -> Vec<String> {
    items.iter().map(|text| (*text).to_owned()).collect()
}

#[test]
fn height_cap_parses_vrchat_selector_caps() {
    assert_eq!(
        profile::height_cap(Some("(mp4/best)[height<=?720]")),
        Some(720)
    );
    assert_eq!(
        profile::height_cap(Some("best[height<=1080]/best")),
        Some(1080)
    );
    assert_eq!(
        profile::height_cap(Some("bv*[protocol^=m3u8_native][height<=?480]+ba")),
        Some(480)
    );
    for none in [None, Some(""), Some("best"), Some("best[height<=?]")] {
        assert_eq!(profile::height_cap(none), None, "{none:?}");
    }
}

fn vrchat_format(height: i32, unity: bool) -> String {
    let pin = if unity { "[protocol^=http]" } else { "" };
    format!("(mp4/best)[height<=?{height}][height>=?64][width>=?64]{pin}")
}

#[test]
fn infer_player_reads_the_unity_protocol_pin_at_every_height() {
    for height in [240, 360, 480, 720, 1080, 2048, 4096] {
        assert_eq!(
            profile::infer_player(Some(&vrchat_format(height, false))),
            Player::AvPro,
            "{height}"
        );
        assert_eq!(
            profile::infer_player(Some(&vrchat_format(height, true))),
            Player::Unity,
            "{height}"
        );
    }
}

#[test]
fn infer_player_ignores_case_in_the_protocol_pin() {
    assert_eq!(
        profile::infer_player(Some(
            "(mp4/best)[height<=?1080][height>=?64][width>=?64][PROTOCOL^=HTTP]"
        )),
        Player::Unity
    );
}

#[test]
fn infer_player_falls_back_to_the_cap_for_a_missing_or_unknown_argument() {
    assert_eq!(profile::infer_player(None), Player::AvPro);
    assert_eq!(profile::infer_player(Some("")), Player::AvPro);
    assert_eq!(
        profile::infer_player(Some(
            "(mp4,webm)[height<=?720][height>=?64][width>=?64]/best[height<=?720][height>=?64][width>=?64]"
        )),
        Player::Unity
    );
    assert_eq!(
        profile::infer_player(Some(
            "mp4[height<=?1080][height>=?64][width>=?64]/best[height<=?1080][height>=?64][width>=?64]"
        )),
        Player::AvPro
    );
    assert_eq!(
        profile::infer_player(Some("best[height<=720]/best")),
        Player::Unity
    );
}

#[test]
fn dash_f_value_matches_spaced_and_equals_forms() {
    assert_eq!(
        profile::dash_f_value(&arguments(&["-f", "best[height<=1080]", "https://x"])),
        Some("best[height<=1080]")
    );
    assert_eq!(
        profile::dash_f_value(&arguments(&["--format", "best", "https://x"])),
        Some("best")
    );
    assert_eq!(
        profile::dash_f_value(&arguments(&["--format=best[height<=720]", "https://x"])),
        Some("best[height<=720]")
    );
    assert_eq!(
        profile::dash_f_value(&arguments(&["--no-playlist", "--format=a=b", "https://x"])),
        Some("a=b")
    );
    assert_eq!(
        profile::dash_f_value(&arguments(&["--format=", "-f", "worst", "https://x"])),
        Some("worst")
    );
    assert_eq!(
        profile::dash_f_value(&arguments(&["-f", "", "--format", "", "https://x"])),
        None
    );
    assert_eq!(
        profile::dash_f_value(&arguments(&["-f", "", "--format", "best", "https://x"])),
        Some("best")
    );
    assert_eq!(
        profile::dash_f_value(&arguments(&["--format=", "https://x"])),
        None
    );
    assert_eq!(profile::dash_f_value(&arguments(&["https://x"])), None);
    assert_eq!(
        profile::dash_f_value(&arguments(&["https://x", "-f"])),
        None
    );
    assert_eq!(
        profile::dash_f_value(&arguments(&["--formats", "best", "https://x"])),
        None
    );
}

#[test]
fn wrapper_request_carries_everything_the_server_needs() {
    for (format, player, height) in [
        (
            "(mp4/best)[height<=?4096][height>=?64][width>=?64]",
            Player::AvPro,
            4096,
        ),
        (
            "(mp4/best)[height<=?720][height>=?64][width>=?64]",
            Player::AvPro,
            720,
        ),
        (
            "(mp4/best)[height<=?720][height>=?64][width>=?64][protocol^=http]",
            Player::Unity,
            720,
        ),
        (
            "(mp4/best)[height<=?1080][height>=?64][width>=?64][protocol^=http]",
            Player::Unity,
            1080,
        ),
    ] {
        assert_eq!(profile::infer_player(Some(format)), player);
        let request = profile::wrapper_request(
            profile::new_request_id(),
            "https://youtu.be/x",
            player,
            Some(format),
            true,
        );
        assert_eq!(request.player, Some(player));
        assert_eq!(request.action, action::RESOLVE);
        assert_eq!(request.id.len(), 32);
        assert_eq!(request.url, "https://youtu.be/x");
        assert_eq!(request.max_height, Some(height));
        assert_eq!(request.vrchat_format_arg.as_deref(), Some(format));
        assert_eq!(
            request.protocol_version,
            Some(wire::CLIENT_PROTOCOL_VERSION)
        );
        assert_eq!(request.skip_native_hint, Some(true));
        let unity = player == Player::Unity;
        let protocols: &[&str] = if unity {
            &wire::UNITY_ACCEPT_PROTOCOLS
        } else {
            &wire::AVPRO_ACCEPT_PROTOCOLS
        };
        let codecs: &[&str] = if unity {
            &wire::UNITY_ACCEPT_CODECS
        } else {
            &wire::AVPRO_ACCEPT_CODECS
        };
        assert_eq!(request.accept_protocols.as_deref().unwrap(), protocols);
        assert_eq!(request.accept_codecs.as_deref().unwrap(), codecs);
        let channels = if unity {
            wire::UNITY_MAX_AUDIO_CHANNELS
        } else {
            wire::AVPRO_MAX_AUDIO_CHANNELS
        };
        assert_eq!(request.max_audio_channels, Some(channels));
        let plain = profile::wrapper_request(
            "x".into(),
            "https://youtu.be/x",
            player,
            Some(format),
            false,
        );
        assert_eq!(plain.skip_native_hint, None);
    }
}

const VRCHAT_ARGUMENT: &str = "(mp4/best)[height<=?2160][height>=?64][width>=?64]";

#[test]
fn cap_height_in_lowers_only_higher_caps() {
    assert_eq!(
        profile::cap_height_in(VRCHAT_ARGUMENT, 1080),
        "(mp4/best)[height<=?1080][height>=?64][width>=?64]"
    );
    let low = "(mp4/best)[height<=?720][height>=?64]";
    assert!(matches!(profile::cap_height_in(low, 1080), Cow::Borrowed(text) if text == low));
    assert_eq!(
        profile::cap_height_in("bv[height<=4320]/bv[height<=1440]/bv[height<=480]", 1080),
        "bv[height<=1080]/bv[height<=1080]/bv[height<=480]"
    );
}

fn avpro(max_height: Option<i32>, format: Option<&str>) -> ResolveRequest {
    ResolveRequest {
        max_height,
        vrchat_format_arg: format.map(str::to_owned),
        ..ResolveRequest::for_player(
            "id-1".into(),
            "https://www.youtube.com/watch?v=x".into(),
            Player::AvPro,
        )
    }
}

#[test]
fn default_quality_cap_caps_avpro_in_both_places() {
    let mut request = avpro(Some(2160), Some(VRCHAT_ARGUMENT));
    assert!(profile::apply_default_quality_cap(&mut request));
    assert_eq!(request.max_height, Some(1080));
    assert_eq!(
        request.vrchat_format_arg.as_deref(),
        Some("(mp4/best)[height<=?1080][height>=?64][width>=?64]")
    );
}

#[test]
fn default_quality_cap_never_raises_and_fills_the_default() {
    let mut low = avpro(Some(480), None);
    assert!(!profile::apply_default_quality_cap(&mut low));
    assert_eq!(low.max_height, Some(480));
    let mut empty = avpro(None, None);
    assert!(profile::apply_default_quality_cap(&mut empty));
    assert_eq!(empty.max_height, Some(1080));
}

#[test]
fn default_quality_cap_leaves_unity_alone() {
    let mut request = avpro(Some(720), Some("(mp4/best)[height<=?720]"));
    request.player = Some(Player::Unity);
    assert!(!profile::apply_default_quality_cap(&mut request));
    assert_eq!(request.max_height, Some(720));
    assert_eq!(
        request.vrchat_format_arg.as_deref(),
        Some("(mp4/best)[height<=?720]")
    );
    assert_eq!(request.prefer_highest, None);
}

#[test]
fn prefer_highest_serializes_only_when_set() {
    let request = avpro(Some(1080), None);
    let json = serde_json::to_string(&request).unwrap();
    assert!(!json.contains("prefer_highest"));
    let mut high_quality = avpro(Some(1080), Some("x"));
    high_quality.prefer_highest = Some(true);
    let json = serde_json::to_string(&high_quality).unwrap();
    assert!(json.contains("\"prefer_highest\":true"));
    assert!(json.contains("\"maxHeight\":1080"));
}

#[test]
fn retry_policy_retries_only_transient_reasons_within_budget() {
    let dip = Some(fallback::DISCOVERY_IN_PROGRESS);
    assert!(retry::should_retry(dip, 0, 15_000));
    assert!(!retry::should_retry(dip, retry::MAX_RETRIES, 15_000));
    assert!(!retry::should_retry(dip, 0, 1_500));
    assert!(retry::should_retry(dip, 0, retry::MIN_BUDGET_FOR_RETRY_MS));
    assert!(!retry::should_retry(
        dip,
        0,
        retry::MIN_BUDGET_FOR_RETRY_MS - 1
    ));
    assert!(retry::should_retry(
        Some(fallback::SERVER_UNREACHABLE),
        0,
        15_000
    ));
    for reason in [
        fallback::ALL_CONFIGS_FAILED,
        fallback::CLIENT_DEADLINE_EXCEEDED,
        fallback::RATE_LIMITED,
        fallback::PROTOCOL_ERROR,
        og_reason::RESOLVER_UNHEALTHY,
        og_reason::RESOLVED_URL_REJECTED,
    ] {
        assert!(!retry::should_retry(Some(reason), 0, 30_000), "{reason}");
    }
    assert!(!retry::should_retry(None, 0, 15_000));
    assert_eq!(retry::MAX_RETRIES, 2);
    assert_eq!(retry::MIN_BUDGET_FOR_RETRY_MS, 2000);
}

#[test]
fn retry_delays_follow_the_ladder_and_the_server_hint() {
    let dip = Some(fallback::DISCOVERY_IN_PROGRESS);
    assert_eq!(retry::next_delay_ms(0), 750);
    assert_eq!(retry::next_delay_ms(1), 2250);
    assert_eq!(
        retry::retry_delay_ms(dip, Some(2000), 0, 24_000),
        Some(2000)
    );
    assert_eq!(retry::retry_delay_ms(dip, Some(25_000), 0, 26_000), None);
    assert_eq!(retry::retry_delay_ms(dip, None, 0, 26_000), Some(750));
    assert_eq!(retry::retry_delay_ms(dip, Some(4800), 0, 6_000), None);
    assert_eq!(
        retry::retry_delay_ms(Some(fallback::SERVER_UNREACHABLE), Some(25_000), 1, 26_000),
        Some(2250)
    );
}

#[test]
fn route_as_unity_swaps_the_player_profile_and_keeps_the_rest() {
    let format = "(mp4/best)[height<=?360][height>=?64][width>=?64]";
    let mut request = profile::wrapper_request(
        "id-1".to_owned(),
        "https://youtu.be/abc",
        Player::AvPro,
        Some(format),
        false,
    );
    assert!(profile::route_as_unity(&mut request));
    let unity = profile::wrapper_request(
        "id-1".to_owned(),
        "https://youtu.be/abc",
        Player::Unity,
        Some(format),
        false,
    );
    assert_eq!(request, unity);
    assert!(!profile::route_as_unity(&mut request));
    assert_eq!(request, unity);

    let mut bare = ResolveRequest {
        id: "id-2".to_owned(),
        url: "https://youtu.be/abc".to_owned(),
        player: Some(Player::AvPro),
        max_height: Some(360),
        ..Default::default()
    };
    assert!(profile::route_as_unity(&mut bare));
    assert_eq!(bare.player, Some(Player::Unity));
    assert_eq!(bare.accept_protocols, None);
    assert_eq!(bare.accept_codecs, None);
    assert_eq!(bare.max_audio_channels, None);
    assert_eq!(bare.max_height, Some(360));
}
