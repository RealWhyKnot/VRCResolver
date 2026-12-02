use std::fs;
use std::time::{Duration, SystemTime};

use crate::common::{ManualClock, UNIX_2026_09_29};
use tempfile::TempDir;
use vrcr_shared::log::Log;
use vrcr_shared::logutil::{self, iso8601_utc, parse_iso8601_utc};
use vrcr_shared::wire::{ResolveResponse, action};
use vrcr_watchdog::resolve_cache::{Key, MAX_FILE_BYTES, ResolveCache};
use vrcr_watchdog::stats::Stats;

const NODE: &str = "us1.vrcresolver.com";
const YT: &str = "https://www.youtube.com/watch?v=x";

struct Fixture {
    dir: TempDir,
    clock: ManualClock,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture {
            dir: TempDir::new().unwrap_or_else(|entry| panic!("{entry}")),
            clock: ManualClock::utc(UNIX_2026_09_29),
        }
    }

    fn path(&self) -> std::path::PathBuf {
        self.dir.path().join("resolve_cache.json")
    }

    fn cache(&self) -> ResolveCache {
        ResolveCache::new(self.path(), self.clock.now(), Log::disabled())
    }

    fn in_hours(&self, height: u64) -> String {
        iso8601_utc(self.clock.get() + Duration::from_secs(height * 3600))
    }
}

fn key<'activity>(
    node: &'activity str,
    url: &'activity str,
    player: &'activity str,
    format: Option<&'activity str>,
    height: i32,
) -> Key<'activity> {
    Key {
        node,
        url,
        player: Some(player),
        format_arg: format,
        max_height: Some(height),
        ..Key::default()
    }
}

fn resolved(expires_at: Option<String>) -> ResolveResponse {
    ResolveResponse {
        action: action::RESOLVED.to_owned(),
        id: "ignored-on-store".to_owned(),
        url: Some(format!(
            "https://stream.example.com/{}",
            uuid::Uuid::new_v4().simple()
        )),
        engine: Some("yt-dlp:no-cookies-default".to_owned()),
        container: Some("mp4".to_owned()),
        video_codec: Some("h264".to_owned()),
        audio_codec: Some("aac".to_owned()),
        protocol: Some("https".to_owned()),
        audio_channels: Some(2),
        expires_at,
        ..ResolveResponse::default()
    }
}

fn playback(url: &str, expires_at: String) -> ResolveResponse {
    ResolveResponse {
        action: action::RESOLVED.to_owned(),
        id: "ignored-on-store".to_owned(),
        url: Some(url.to_owned()),
        engine: Some("yt-dlp:no-cookies-default".to_owned()),
        protocol: Some("hls".to_owned()),
        expires_at: Some(expires_at),
        ..ResolveResponse::default()
    }
}

#[test]
fn lookup_on_missing_file_returns_none() {
    let fixture = Fixture::new();
    assert!(
        fixture
            .cache()
            .lookup(&key(NODE, YT, "avpro", None, 1080), "req-1")
            .is_none()
    );
}

#[test]
fn store_then_lookup_round_trips_with_id_restamped() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let response = resolved(Some(fixture.in_hours(2)));
    let cache_key = key(NODE, YT, "avpro", Some("(mp4/best)[height<=?1080]"), 1080);
    cache.store(&cache_key, &response);

    let hit = cache
        .lookup(&cache_key, "req-2")
        .unwrap_or_else(|| panic!("miss"));
    assert_eq!(hit.action, action::RESOLVED);
    let json = String::from_utf8_lossy(&hit.frame).into_owned();
    assert!(json.contains("\"id\":\"req-2\""), "{json}");
    assert!(!json.contains("ignored-on-store"));
    assert!(json.contains(response.url.as_deref().unwrap_or("?")));
}

#[test]
fn lookups_that_differ_in_any_key_part_miss() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    cache.store(
        &key(NODE, YT, "avpro", Some("fmt-A"), 1080),
        &resolved(Some(fixture.in_hours(1))),
    );

    assert!(
        cache
            .lookup(&key(NODE, YT, "unity", Some("fmt-A"), 1080), "r")
            .is_none()
    );
    assert!(
        cache
            .lookup(&key(NODE, YT, "avpro", Some("fmt-B"), 1080), "r")
            .is_none()
    );
    assert!(
        cache
            .lookup(
                &key("eu1.vrcresolver.com", YT, "avpro", Some("fmt-A"), 1080),
                "r"
            )
            .is_none()
    );
    assert!(
        cache
            .lookup(&key(NODE, YT, "avpro", Some("fmt-A"), 2160), "r")
            .is_none()
    );
    assert!(
        cache
            .lookup(&key(NODE, YT, "avpro", Some("fmt-A"), 1080), "r")
            .is_some()
    );
}

#[test]
fn store_skips_fallback_native_responses() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let response = ResolveResponse {
        action: action::FALLBACK_NATIVE.to_owned(),
        reason: Some("discovery_in_progress".to_owned()),
        expires_at: Some(fixture.in_hours(1)),
        ..ResolveResponse::default()
    };
    assert!(
        cache
            .store(&key(NODE, YT, "avpro", None, 1080), &response)
            .is_none()
    );
    assert_eq!(cache.count(), 0);
}

#[test]
fn store_applies_the_default_ttl_when_the_server_omits_expires_at() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let cache_key = key(NODE, YT, "avpro", None, 1080);
    let effective = cache.store(&cache_key, &resolved(None)).unwrap_or_default();
    let at = parse_iso8601_utc(&effective).unwrap_or_else(|| panic!("{effective}"));
    assert_eq!(
        at.duration_since(fixture.clock.get()).ok(),
        Some(Duration::from_secs(300))
    );
    assert_eq!(cache.count(), 1);
    assert!(cache.lookup(&cache_key, "r").is_some());
}

#[test]
fn lookup_treats_an_entry_inside_the_safety_margin_as_a_miss_and_evicts_it() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let cache_key = key(NODE, YT, "avpro", None, 1080);
    cache.store(
        &cache_key,
        &resolved(Some(iso8601_utc(
            fixture.clock.get() + Duration::from_secs(60),
        ))),
    );
    assert_eq!(cache.count(), 1);
    fixture.clock.advance(Duration::from_secs(35));
    assert!(cache.lookup(&cache_key, "r").is_none());
    assert_eq!(cache.count(), 0);
}

#[test]
fn store_skips_a_response_that_expires_inside_the_safety_margin() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let cache_key = key(NODE, YT, "unity", None, 360);
    for seconds in [0, 5, 30] {
        let expires_at = iso8601_utc(fixture.clock.get() + Duration::from_secs(seconds));
        assert_eq!(cache.store(&cache_key, &resolved(Some(expires_at))), None);
    }
    assert_eq!(cache.count(), 0);
    assert!(cache.lookup(&cache_key, "r").is_none());
    cache.flush_now();
    assert!(!fixture.path().exists());
    let expires_at = iso8601_utc(fixture.clock.get() + Duration::from_secs(31));
    assert_eq!(
        cache.store(&cache_key, &resolved(Some(expires_at.clone()))),
        Some(expires_at)
    );
    assert_eq!(cache.count(), 1);
}

#[test]
fn a_near_expired_response_evicts_the_older_entry_for_that_key() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let cache_key = key(NODE, YT, "avpro", None, 1080);
    let other_key = key(NODE, YT, "avpro", None, 720);
    cache.store(&cache_key, &resolved(Some(fixture.in_hours(1))));
    cache.store(&other_key, &resolved(Some(fixture.in_hours(1))));
    cache.flush_now();
    assert_eq!(cache.count(), 2);
    let short_lived = iso8601_utc(fixture.clock.get() + Duration::from_secs(10));
    assert_eq!(cache.store(&cache_key, &resolved(Some(short_lived))), None);
    assert_eq!(cache.count(), 1);
    assert!(cache.lookup(&cache_key, "r").is_none());
    assert!(cache.lookup(&other_key, "r").is_some());
    cache.flush_now();
    let reopened = fixture.cache();
    assert_eq!(reopened.count(), 1);
    assert!(reopened.lookup(&cache_key, "r").is_none());
}

#[test]
fn entries_expire_as_the_clock_moves() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let cache_key = key(NODE, YT, "avpro", None, 1080);
    cache.store(&cache_key, &resolved(Some(fixture.in_hours(1))));
    fixture.clock.advance(Duration::from_secs(3600 - 31));
    assert!(cache.lookup(&cache_key, "r").is_some());
    fixture.clock.advance(Duration::from_secs(2));
    assert!(cache.lookup(&cache_key, "r").is_none());
}

#[test]
fn evict_by_url_drops_every_combo_for_that_url() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let url = "https://www.youtube.com/watch?v=stale";
    let other = "https://other.example.com/x";
    cache.store(
        &key(NODE, url, "avpro", Some("fmt-A"), 1080),
        &resolved(Some(fixture.in_hours(1))),
    );
    cache.store(
        &key(NODE, url, "avpro", Some("fmt-B"), 1080),
        &resolved(Some(fixture.in_hours(1))),
    );
    cache.store(
        &key(NODE, url, "unity", None, 1080),
        &resolved(Some(fixture.in_hours(1))),
    );
    cache.store(
        &key(NODE, other, "avpro", None, 1080),
        &resolved(Some(fixture.in_hours(1))),
    );
    assert_eq!(cache.count(), 4);

    assert_eq!(cache.evict_by_url(url), 3);
    assert_eq!(cache.count(), 1);
    assert!(
        cache
            .lookup(&key(NODE, url, "avpro", Some("fmt-A"), 1080), "r")
            .is_none()
    );
    assert!(
        cache
            .lookup(&key(NODE, other, "avpro", None, 1080), "r")
            .is_some()
    );
}

#[test]
fn evict_by_url_matches_the_resolved_playback_url() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let source = "https://www.youtube.com/watch?v=stale";
    let play = "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=abc";
    let cache_key = key(NODE, source, "avpro", None, 1080);
    cache.store(&cache_key, &playback(play, fixture.in_hours(1)));
    assert_eq!(cache.evict_by_url(play), 1);
    assert!(cache.lookup(&cache_key, "r").is_none());
}

#[test]
fn source_url_for_resolved_round_trips_after_store() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let source = "https://www.youtube.com/watch?v=abc";
    let play = "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=xyz";
    cache.store(
        &key(NODE, source, "avpro", None, 1080),
        &playback(play, fixture.in_hours(1)),
    );
    assert_eq!(cache.source_url_for_resolved(play).as_deref(), Some(source));
    assert!(
        cache
            .source_url_for_resolved(
                "https://us1.vrcresolver.com/api/proxy/manifest.m3u8?q=missing"
            )
            .is_none()
    );
}

#[test]
fn cap_evicts_the_oldest_fetched_at_first() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let expires = fixture.in_hours(10);
    for index in 0..502 {
        let url = format!("https://example.com/v={index}");
        cache.store(
            &key(NODE, &url, "avpro", None, 1080),
            &resolved(Some(expires.clone())),
        );
        fixture.clock.advance(Duration::from_millis(1));
    }
    assert_eq!(cache.count(), 500);
    assert!(
        cache
            .lookup(
                &key(NODE, "https://example.com/v=0", "avpro", None, 1080),
                "r"
            )
            .is_none()
    );
    assert!(
        cache
            .lookup(
                &key(NODE, "https://example.com/v=1", "avpro", None, 1080),
                "r"
            )
            .is_none()
    );
    assert!(
        cache
            .lookup(
                &key(NODE, "https://example.com/v=501", "avpro", None, 1080),
                "r"
            )
            .is_some()
    );
}

#[test]
fn persisted_state_survives_flush_and_a_fresh_instance() {
    let fixture = Fixture::new();
    let cache_key = key(
        NODE,
        "https://www.youtube.com/watch?v=persist",
        "avpro",
        Some("fmt"),
        1080,
    );
    let first = fixture.cache();
    first.store(&cache_key, &resolved(Some(fixture.in_hours(2))));
    first.flush_now();
    assert!(fixture.path().exists());

    let hit = fixture
        .cache()
        .lookup(&cache_key, "r-after-restart")
        .unwrap_or_else(|| panic!("miss"));
    assert!(String::from_utf8_lossy(&hit.frame).contains("\"id\":\"r-after-restart\""));
}

#[test]
fn debounced_flush_writes_the_file_without_an_explicit_flush() {
    let fixture = Fixture::new();
    let cache = ResolveCache::with_debounce(
        fixture.path(),
        fixture.clock.now(),
        Log::disabled(),
        Duration::from_millis(50),
    );
    cache.store(
        &key(NODE, YT, "avpro", None, 1080),
        &resolved(Some(fixture.in_hours(1))),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !fixture.path().exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let text = fs::read_to_string(fixture.path()).unwrap_or_default();
    assert!(text.starts_with("{\"version\":2,\"entries\":{"), "{text}");
    assert!(!fixture.dir.path().join("resolve_cache.json.new").exists());
}

#[test]
fn persisted_resolve_metadata_round_trips() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let cache_key = key(NODE, YT, "avpro", Some("fmt"), 1080);
    let expires = fixture.in_hours(1);
    cache.store(
        &cache_key,
        &ResolveResponse {
            action: action::RESOLVED.to_owned(),
            id: "i".to_owned(),
            url: Some("https://x/".to_owned()),
            expires_at: Some(expires.clone()),
            ..ResolveResponse::default()
        },
    );
    cache.flush_now();
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.path()).unwrap_or_default()).unwrap_or_default();
    let hash = cache_key.hash();
    let entry = &value["entries"][&hash];
    assert_eq!(entry["key"], hash.as_str());
    assert_eq!(entry["node"], NODE);
    assert_eq!(entry["url"], YT);
    assert_eq!(entry["player"], "avpro");
    assert_eq!(entry["format_arg"], "fmt");
    assert_eq!(entry["expires_at"], expires.as_str());
    assert_eq!(entry["response"]["url"], "https://x/");
    assert_eq!(
        entry["fetched_at"],
        iso8601_utc(fixture.clock.get()).as_str()
    );
}

#[test]
fn a_legacy_cache_file_cannot_supply_a_selection_profile() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let cache_key = key(NODE, YT, "avpro", Some("fmt"), 1080);
    cache.store(&cache_key, &resolved(Some(fixture.in_hours(1))));
    cache.flush_now();
    let mut file: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.path()).expect("cache file")).expect("cache JSON");
    file["version"] = 1.into();
    fs::write(fixture.path(), file.to_string()).expect("legacy file");
    let reopened = fixture.cache();
    assert_eq!(reopened.count(), 0);
    assert!(reopened.lookup(&cache_key, "new-request").is_none());
}

#[test]
fn load_drops_already_expired_entries() {
    let fixture = Fixture::new();
    let fresh = fixture.in_hours(2);
    let stale = iso8601_utc(fixture.clock.get() + Duration::from_secs(5));
    let entry = |cache_key: &str, expires: &str| {
        format!(
            "\"{cache_key}\":{{\"key\":\"{cache_key}\",\"node\":\"n\",\"url\":\"u-{cache_key}\",\"player\":\"avpro\",\"format_arg\":\"fixture\",\"response\":{{\"action\":\"resolved\",\"id\":\"i\",\"url\":\"https://x/\",\"expires_at\":\"{expires}\"}},\"fetched_at\":\"2026-01-01T00:00:00Z\",\"expires_at\":\"{expires}\"}}"
        )
    };
    let text = format!(
        "{{\"version\":2,\"entries\":{{{},{}}}}}",
        entry("keep", &fresh),
        entry("drop", &stale)
    );
    fs::write(fixture.path(), text).unwrap_or_else(|entry| panic!("{entry}"));
    assert_eq!(fixture.cache().count(), 1);
}

#[test]
fn corrupt_file_loads_as_an_empty_cache() {
    let fixture = Fixture::new();
    fs::write(fixture.path(), "this is not json{[}").unwrap_or_else(|entry| panic!("{entry}"));
    let cache = fixture.cache();
    assert_eq!(cache.count(), 0);
    let cache_key = key(NODE, YT, "avpro", None, 1080);
    cache.store(&cache_key, &resolved(Some(fixture.in_hours(1))));
    assert!(cache.lookup(&cache_key, "r").is_some());
}

#[test]
fn oversized_file_is_renamed_aside_and_treated_as_a_miss() {
    let fixture = Fixture::new();
    fs::write(
        fixture.path(),
        vec![0u8; usize::try_from(MAX_FILE_BYTES).expect("test file cap fits memory") + 1],
    )
    .unwrap_or_else(|entry| panic!("{entry}"));
    assert_eq!(fixture.cache().count(), 0);
    assert!(!fixture.path().exists());
    let aside: Vec<_> = fs::read_dir(fixture.dir.path())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("resolve_cache.json.oversized-")
        })
        .collect();
    assert_eq!(aside.len(), 1);
}

#[test]
fn iso8601_parser_reads_the_shapes_servers_and_the_old_client_write() {
    let base = parse_iso8601_utc("2026-10-14T05:06:07Z").unwrap_or_else(|| panic!("basic"));
    assert_eq!(iso8601_utc(base), "2026-10-14T05:06:07.0000000Z");
    for (text, offset_ms) in [
        ("2026-10-14T05:06:07.1234567Z", 123),
        ("2026-10-14T05:06:07.5+00:00", 500),
        ("2026-10-14T07:06:07+02:00", 0),
        ("2026-10-14T00:06:07-05:00", 0),
        ("2026-10-14T05:06:07", 0),
        (" 2026-10-14 05:06:07z ", 0),
    ] {
        let timestamp = parse_iso8601_utc(text).unwrap_or_else(|| panic!("{text}"));
        let delta = timestamp
            .duration_since(base)
            .unwrap_or_default()
            .as_millis();
        assert_eq!(delta, offset_ms, "{text}");
    }
    for bad in [
        "",
        "2026-10-14",
        "2026-13-01T00:00:00Z",
        "2026-10-14T05:06:07.Z",
        "2026-10-14T05:06:07+0200",
        "garbage",
    ] {
        assert!(parse_iso8601_utc(bad).is_none(), "{bad}");
    }
    let now = SystemTime::now();
    let back =
        parse_iso8601_utc(&logutil::iso8601_utc(now)).unwrap_or_else(|| panic!("round trip"));
    assert!(now.duration_since(back).unwrap_or_default() < Duration::from_micros(1));
}

#[test]
fn stats_count_upstream_relay_traffic_separately() {
    let stats = Stats::default();
    let now = SystemTime::now();
    stats.record_relay_request(true);
    stats.record_relay_bytes(true, 100, now);
    stats.record_relay_bytes(false, 25, now);
    let activity = stats.activity();
    assert_eq!(activity.relay_requests, 1);
    assert_eq!(activity.relay_bytes, 125);
    assert_eq!(activity.upstream_relay_requests, 1);
    assert_eq!(activity.upstream_relay_bytes, 100);
    assert!(activity.last_relay.is_some() && activity.last_upstream_relay.is_some());
    assert!(activity.relay_active(now, Duration::from_secs(1)));
    assert!(activity.upstream_active(now, Duration::from_secs(1)));
    assert!(!activity.relay_active(now + Duration::from_secs(2), Duration::from_secs(1)));
}

#[test]
fn stats_bandwidth_reports_recent_bytes_by_second() {
    let stats = Stats::default();
    let now = parse_iso8601_utc("2026-05-10T12:00:10Z").unwrap_or_else(|| panic!("time"));
    stats.record_relay_bytes(true, 1000, now - Duration::from_secs(2));
    stats.record_relay_bytes(true, 2000, now);
    stats.record_relay_bytes(true, 3000, now);
    let bandwidth = stats.bandwidth(now, 4);
    assert_eq!(bandwidth.history, [0, 1000, 0, 5000]);
    assert_eq!(bandwidth.current, 5000);
    assert_eq!(bandwidth.peak, 5000);
    assert!(bandwidth.has_traffic());
}
