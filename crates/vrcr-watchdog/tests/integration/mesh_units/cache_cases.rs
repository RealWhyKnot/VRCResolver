use super::*;

#[test]
fn welcome_cache_missing_file_is_a_miss() {
    let cache_dir = cache_dir();
    assert_eq!(cache(&cache_dir).get("us1.vrcresolver.com"), None);
}

#[test]
fn welcome_cache_round_trips_per_node() {
    let cache_dir = cache_dir();
    let first = WelcomeFrame {
        engines: owned(&["yt-dlp"]),
        features: owned(&["v3_compression"]),
        warp_active: Some(true),
        server_version: Some("v1".to_owned()),
        yt_dlp_version: Some("yd1".to_owned()),
        ..welcome(Some("node1"))
    };
    let second = WelcomeFrame {
        engines: owned(&["yt-dlp", "ffmpeg"]),
        features: owned(&["v3_compression", "welcome_hash_ack"]),
        warp_active: Some(false),
        server_version: Some("v2".to_owned()),
        yt_dlp_version: Some("yd2".to_owned()),
        ..welcome(Some("node2"))
    };
    let writer = cache(&cache_dir);
    writer.store("us1.vrcresolver.com", &first, "hash1");
    writer.store("eu1.vrcresolver.com", &second, "hash2");
    let reopened = cache(&cache_dir);
    let us1 = reopened
        .get("us1.vrcresolver.com")
        .unwrap_or_else(|| panic!("us1 missing"));
    let eu1 = reopened
        .get("eu1.vrcresolver.com")
        .unwrap_or_else(|| panic!("eu1 missing"));
    assert_eq!(us1.welcome_hash.as_deref(), Some("hash1"));
    assert_eq!(us1.node.as_deref(), Some("node1"));
    assert_eq!(us1.warp_active, Some(true));
    assert_eq!(us1.server_version.as_deref(), Some("v1"));
    assert_eq!(us1.yt_dlp_version.as_deref(), Some("yd1"));
    assert!(us1.stored_at.is_some());
    assert_eq!(eu1.welcome_hash.as_deref(), Some("hash2"));
    assert_eq!(eu1.engines.as_ref().map(Vec::len), Some(2));
    assert_eq!(eu1.warp_active, Some(false));
}

#[test]
fn welcome_cache_nodes_do_not_evict_each_other() {
    let cache_dir = cache_dir();
    let welcome_cache = cache(&cache_dir);
    welcome_cache.store("us1.vrcresolver.com", &welcome(Some("node1")), "h1");
    welcome_cache.store("eu1.vrcresolver.com", &welcome(Some("node2")), "h2");
    assert_eq!(
        welcome_cache
            .get("us1.vrcresolver.com")
            .and_then(|entry| entry.welcome_hash)
            .as_deref(),
        Some("h1")
    );
    assert_eq!(
        welcome_cache
            .get("eu1.vrcresolver.com")
            .and_then(|entry| entry.welcome_hash)
            .as_deref(),
        Some("h2")
    );
}

#[test]
fn welcome_cache_lookup_ignores_ascii_case_and_restore_replaces() {
    let cache_dir = cache_dir();
    let welcome_cache = cache(&cache_dir);
    welcome_cache.store("US1.vrcresolver.com", &welcome(None), "h1");
    assert_eq!(
        welcome_cache
            .get("us1.VRCRESOLVER.com")
            .and_then(|entry| entry.welcome_hash)
            .as_deref(),
        Some("h1")
    );
    welcome_cache.store("us1.vrcresolver.com", &welcome(None), "h2");
    let text = fs::read_to_string(&cache_dir.path).unwrap_or_default();
    assert!(!text.contains("US1."), "{text}");
    assert_eq!(
        welcome_cache
            .get("US1.vrcresolver.com")
            .and_then(|entry| entry.welcome_hash)
            .as_deref(),
        Some("h2")
    );
}

#[test]
fn welcome_cache_invalidate_removes_only_that_node() {
    let cache_dir = cache_dir();
    let welcome_cache = cache(&cache_dir);
    welcome_cache.store("us1.vrcresolver.com", &welcome(None), "h1");
    welcome_cache.store("eu1.vrcresolver.com", &welcome(None), "h2");
    welcome_cache.invalidate("us1.vrcresolver.com");
    assert_eq!(welcome_cache.get("us1.vrcresolver.com"), None);
    assert!(welcome_cache.get("eu1.vrcresolver.com").is_some());
}

#[test]
fn welcome_cache_corrupt_file_is_a_miss() {
    let cache_dir = cache_dir();
    fs::write(&cache_dir.path, "{ this is not valid json")
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(cache(&cache_dir).get("us1.vrcresolver.com"), None);
}

#[test]
fn welcome_cache_null_file_is_a_miss_and_can_be_overwritten() {
    let cache_dir = cache_dir();
    fs::write(&cache_dir.path, "null").unwrap_or_else(|error| panic!("{error}"));
    let welcome_cache = cache(&cache_dir);
    assert_eq!(welcome_cache.get("n"), None);
    welcome_cache.store("n", &welcome(None), "h");
    assert!(welcome_cache.get("n").is_some());
}

#[test]
fn welcome_cache_write_leaves_no_temporary_file() {
    let cache_dir = cache_dir();
    cache(&cache_dir).store("node1", &welcome(None), "h");
    assert!(cache_dir.path.exists());
    assert!(!identity::sibling(&cache_dir.path, ".new").exists());
}

#[test]
fn welcome_cache_empty_node_is_a_miss() {
    let cache_dir = cache_dir();
    let welcome_cache = cache(&cache_dir);
    welcome_cache.store("", &welcome(None), "h");
    assert_eq!(welcome_cache.get(""), None);
    assert!(!cache_dir.path.exists());
}

#[test]
fn welcome_cache_empty_hash_is_not_stored() {
    let cache_dir = cache_dir();
    let welcome_cache = cache(&cache_dir);
    welcome_cache.store("node1", &welcome(None), "");
    assert_eq!(welcome_cache.get("node1"), None);
    assert!(!cache_dir.path.exists());
}

#[test]
fn welcome_cache_oversized_file_is_a_miss_and_moved_aside() {
    let cache_dir = cache_dir();
    let cap = usize::try_from(welcome_cache::MAX_FILE_BYTES).unwrap_or(65_536);
    let mut bytes = vec![0u8; cap + 1];
    bytes[0] = b'{';
    fs::write(&cache_dir.path, &bytes).unwrap_or_else(|error| panic!("{error}"));
    let log_path = cache_dir.dir.join("watchdog.log");
    let welcome_cache = WelcomeCache::new(cache_dir.path.clone(), Log::to_file(&log_path));
    assert_eq!(welcome_cache.get("us1.vrcresolver.com"), None);
    assert!(!cache_dir.path.exists());
    let aside: Vec<String> = list(&cache_dir.dir)
        .into_iter()
        .filter(|name| name.starts_with("v3_welcome_cache.json.oversized-"))
        .collect();
    assert_eq!(aside.len(), 1, "{aside:?}");
    assert_eq!(
        fs::metadata(cache_dir.dir.join(&aside[0]))
            .map(|metadata| metadata.len())
            .unwrap_or(0),
        welcome_cache::MAX_FILE_BYTES + 1
    );
    let log = fs::read_to_string(&log_path).unwrap_or_default();
    assert!(log.contains("[v3-cache] oversized cache file"), "{log}");
}

#[cfg(windows)]
#[test]
fn welcome_cache_failed_save_cleans_its_temporary_file() {
    let cache_dir = cache_dir();
    let welcome_cache = cache(&cache_dir);
    welcome_cache.store("us1.vrcresolver.com", &welcome(None), "h0");
    {
        let _lock = lock_exclusively(&cache_dir.path);
        welcome_cache.store("us1.vrcresolver.com", &welcome(None), "h1");
    }
    assert!(!identity::sibling(&cache_dir.path, ".new").exists());
    assert_eq!(
        welcome_cache
            .get("us1.vrcresolver.com")
            .and_then(|entry| entry.welcome_hash)
            .as_deref(),
        Some("h0")
    );
}

#[test]
fn welcome_cache_keeps_the_welcome_hosts_fields() {
    let cache_dir = cache_dir();
    let welcome_cache = cache(&cache_dir);
    let frame = WelcomeFrame {
        features: owned(&[feature::WELCOME_HOSTS]),
        first_party_hosts: owned(&["vrcresolver.com", "whyknot.dev"]),
        playback_proxy_paths: owned(&["/api/proxy", "/api/stream"]),
        ..welcome(Some("node1"))
    };
    welcome_cache.store("us1.vrcresolver.com", &frame, "hash1");
    let entry = welcome_cache
        .get("us1.vrcresolver.com")
        .unwrap_or_else(|| panic!("entry missing"));
    assert_eq!(
        entry.first_party_hosts,
        owned(&["vrcresolver.com", "whyknot.dev"])
    );
    assert_eq!(
        entry.playback_proxy_paths,
        owned(&["/api/proxy", "/api/stream"])
    );
}

#[test]
fn welcome_cache_keeps_the_native_fallback_hosts_across_a_restart() {
    let cache_dir = cache_dir();
    let frame = WelcomeFrame {
        native_fallback_hosts: owned(&["*.native.example.test", "ksync.arcanescripts.com"]),
        ..welcome(Some("node1"))
    };
    cache(&cache_dir).store("us1.vrcresolver.com", &frame, "hash1");
    let entry = cache(&cache_dir)
        .get("us1.vrcresolver.com")
        .unwrap_or_else(|| panic!("entry missing"));
    assert_eq!(
        entry.native_fallback_hosts,
        owned(&["*.native.example.test", "ksync.arcanescripts.com"])
    );
    cache(&cache_dir).store("us1.vrcresolver.com", &welcome(Some("node1")), "hash2");
    let cleared = cache(&cache_dir)
        .get("us1.vrcresolver.com")
        .unwrap_or_else(|| panic!("entry missing"));
    assert_eq!(cleared.native_fallback_hosts, None);
}
