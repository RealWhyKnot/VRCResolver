use super::*;

#[tokio::test]
async fn cached_welcome_alone_keeps_the_reconnect_backoff() {
    let harness = Harness::v3(true);
    harness
        .client
        .inner
        .reconnect_attempt
        .store(4, std::sync::atomic::Ordering::SeqCst);

    harness
        .json(r#"{"action":"welcome_cached","protocol_version":3,"node":"node1"}"#)
        .await;

    assert_eq!(harness.client.reconnect_attempt(), 4);
    assert_eq!(harness.client.server_protocol_version(), 3);
}

#[tokio::test]
async fn full_welcome_alone_keeps_the_reconnect_backoff() {
    let harness = Harness::v3(false);
    harness
        .client
        .inner
        .reconnect_attempt
        .store(4, std::sync::atomic::Ordering::SeqCst);

    harness
        .json(r#"{"action":"welcome","protocol_version":3,"node":"node1"}"#)
        .await;

    assert_eq!(harness.client.reconnect_attempt(), 4);
}

#[tokio::test]
async fn cached_welcome_without_a_local_entry_keeps_the_backoff() {
    let harness = Harness::v3(false);
    harness
        .client
        .inner
        .reconnect_attempt
        .store(4, std::sync::atomic::Ordering::SeqCst);

    harness
        .json(r#"{"action":"welcome_cached","protocol_version":3,"node":"node1"}"#)
        .await;

    assert_eq!(harness.client.reconnect_attempt(), 4);
    assert!(
        harness
            .log()
            .contains("welcome_cached but local entry missing -- invalidating + reconnecting")
    );
}

#[tokio::test]
async fn welcome_records_the_server_and_applies_its_hosts() {
    let harness = Harness::new();

    harness.json(
        r#"{"action":"welcome","protocol_version":9,"node":"node1","server_version":"s1","yt_dlp_version":"y1","warp_active":true,"features":["welcome_hosts"],"first_party_hosts":["example.org"],"playback_proxy_paths":["/p"]}"#,
    )
    .await;

    assert_eq!(harness.client.server_protocol_version(), 3);
    assert_eq!(harness.client.server_node().as_deref(), Some("node1"));
    assert_eq!(harness.client.server_version().as_deref(), Some("s1"));
    assert_eq!(harness.client.yt_dlp_version().as_deref(), Some("y1"));
    assert_eq!(harness.client.warp_active(), Some(true));
    let policy = harness.client.first_party();
    let policy = policy
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(
        policy
            .host_families()
            .iter()
            .any(|field| field == "example.org")
    );
    drop(policy);
    assert!(harness.log().contains(
        "welcome node=node1 v=9 (negotiated=3) server=s1 yt-dlp=y1 warp_active=true features=[welcome_hosts]"
    ));
}

#[tokio::test]
async fn welcome_without_features_warns_and_keeps_the_default_hosts() {
    let harness = Harness::new();
    let before = harness
        .client
        .first_party()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .host_families()
        .to_vec();

    harness.json(r#"{"action":"welcome","protocol_version":1,"node":"fake","first_party_hosts":["evil.example"]}"#)
        .await;

    assert!(
        harness
            .log()
            .contains("welcome missing required field: features")
    );
    let after = harness
        .client
        .first_party()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .host_families()
        .to_vec();
    assert_eq!(before, after);
}

#[tokio::test]
async fn v3_welcome_with_a_hash_is_cached_for_the_next_connect() {
    let harness = Harness::v3(false);

    harness.json(r#"{"action":"welcome","protocol_version":3,"node":"node1","features":[],"welcome_hash":"h9"}"#)
        .await;

    let entry = harness
        .client
        .inner
        .welcome_cache
        .get(PROXY_HOST)
        .unwrap_or_else(|| panic!("not cached"));
    assert_eq!(entry.welcome_hash.as_deref(), Some("h9"));
}

#[tokio::test]
async fn welcome_on_a_non_v3_link_is_not_cached() {
    let harness = Harness::new();
    super::super::lock(&harness.client.inner.server).current_host = PROXY_HOST.to_owned();

    harness.json(r#"{"action":"welcome","protocol_version":3,"node":"node1","features":[],"welcome_hash":"h9"}"#)
        .await;

    assert!(harness.client.inner.welcome_cache.get(PROXY_HOST).is_none());
}

#[tokio::test]
async fn cached_welcome_hydrates_the_server_from_the_local_entry() {
    let harness = Harness::v3(true);

    harness.json(r#"{"action":"welcome_cached","protocol_version":3,"warp_active":true,"negotiated_format":"msgpack"}"#)
        .await;

    assert_eq!(harness.client.server_node().as_deref(), Some("node1"));
    assert_eq!(harness.client.server_version().as_deref(), Some("s1"));
    assert_eq!(harness.client.warp_active(), Some(true));
    assert_eq!(harness.client.negotiated_format(), "msgpack");
    assert!(harness.client.inner.is_msgpack());
    let policy = harness.client.first_party();
    assert!(
        policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .host_families()
            .iter()
            .any(|field| field == "example.org")
    );
    assert!(
        harness
            .log()
            .contains("[mesh][v3] welcome_cached hit node=node1 v=3 negotiated_format=msgpack")
    );
}

#[tokio::test]
async fn cached_welcome_on_a_non_v3_link_is_a_protocol_error() {
    let harness = Harness::new();

    harness
        .json(r#"{"action":"welcome_cached","protocol_version":3}"#)
        .await;

    assert!(
        harness
            .log()
            .contains("welcome_cached received on non-v3 connection")
    );
    assert_eq!(harness.client.server_protocol_version(), 0);
}

#[tokio::test]
async fn malformed_welcome_does_not_log_invalid_values() {
    let harness = Harness::new();
    harness
        .json(r#"{"action":"welcome","protocol_version":"private-version"}"#)
        .await;
    let output = format!("{}{}", harness.output.text(), harness.log());
    assert!(output.contains("welcome parse failed"));
    assert!(!output.contains("private-version"), "{output}");
}
