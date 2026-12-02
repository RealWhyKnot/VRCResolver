use super::*;

#[tokio::test]
async fn v3_link_sends_client_hello_and_reuses_the_cached_welcome_on_reconnect() {
    let mut options = Options::new(policy(|_| Mode::Accept));
    options.v3 = true;
    options.welcome = v3_welcome(false);
    let server = Server::start(options).await;
    let rig = client_for(&server, |config| config.next_backoff_ms = fixed_backoff(50));
    rig.client.start();
    wait_until(
        || rig.client.server_protocol_version() == 3,
        5_000,
        "v3 welcome",
    )
    .await;

    let first = resolve(&rig.client, "r1", Duration::from_secs(10)).await;
    rig.client.drop_connection();
    wait_until(|| server.connections() >= 2, 5_000, "second connection").await;
    let second = resolve(&rig.client, "r2", Duration::from_secs(10)).await;

    assert_eq!(first.action, action::RESOLVED);
    assert_eq!(second.action, action::RESOLVED);
    let hellos: Vec<Value> = server.record(|record| {
        record
            .texts
            .iter()
            .filter(|(_, value)| value["action"] == action::CLIENT_HELLO)
            .map(|(_, value)| value.clone())
            .collect()
    });
    assert_eq!(hellos.len(), 2);
    assert!(hellos[0].get("welcome_hash").is_none());
    assert_eq!(hellos[1]["welcome_hash"], "hash1");
    assert_eq!(
        hellos[0]["accept_formats"],
        serde_json::json!(["msgpack", "json"])
    );
    assert_eq!(hellos[0]["client_id"].as_str().map(str::len), Some(32));
    assert_eq!(hellos[0]["client_id"], hellos[1]["client_id"]);
    assert!(
        rig.log()
            .contains("[mesh][v3] welcome_cached hit node=node1 v=3")
    );
    assert_eq!(rig.client.server_version().as_deref(), Some("s1"));
    rig.client.stop().await;
}

#[tokio::test]
async fn v3_client_id_survives_a_restart() {
    let mut options = Options::new(policy(|_| Mode::Accept));
    options.v3 = true;
    options.welcome = v3_welcome(false);
    let server = Server::start(options).await;
    let dir = tempfile::TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let path = dir.path().to_path_buf();
    let rig = client_in(dir, &server, |_| {});
    let id = rig.client.client_id().to_owned();
    let again = vrcr_watchdog::mesh::identity::load_or_create(
        &path.join(vrcr_watchdog::mesh::identity::FILE_NAME),
    );
    assert_eq!(id, again);
}

#[tokio::test]
async fn msgpack_link_decodes_binary_answers() {
    let mut options = Options::new(policy(|_| Mode::Accept)).on_resolve(handler(
        |connection: Connection, id: String| async move {
            let mut output = Vec::new();
            let frame = rmpv::Value::Array(vec![
                rmpv::Value::from(action::RESOLVED),
                rmpv::Value::from(id.as_str()),
                rmpv::Value::from(MEDIA),
            ]);
            rmpv::encode::write_value(&mut output, &frame)
                .unwrap_or_else(|error| panic!("{error}"));
            connection.binary(output);
        },
    ));
    options.v3 = true;
    options.welcome = v3_welcome(true);
    let server = Server::start(options).await;
    let rig = client_for(&server, |_| {});
    rig.client.start();
    wait_until(
        || rig.client.negotiated_format() == "msgpack",
        5_000,
        "msgpack welcome",
    )
    .await;

    let result = resolve(&rig.client, "r1", Duration::from_secs(10)).await;

    assert_eq!(result.action, action::RESOLVED);
    let frame: Value =
        serde_json::from_slice(&result.frame).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(frame["url"], MEDIA);
    assert_eq!(frame["id"], "r1");
    rig.client.stop().await;
}

#[tokio::test]
async fn binary_frame_on_a_json_link_drops_the_connection() {
    let server = Server::start(Options::new(policy(|_| Mode::Accept)).on_resolve(handler(
        |connection: Connection, id: String| async move {
            if connection.index == 1 {
                connection.binary(vec![0x91, 0xA4, b'p', b'o', b'n', b'g']);
            } else {
                connection.resolved(&id);
            }
        },
    )))
    .await;
    let rig = client_for(&server, |config| config.next_backoff_ms = fixed_backoff(50));
    rig.client.start();

    let result = resolve(&rig.client, "r1", Duration::from_secs(10)).await;

    assert_eq!(result.action, action::RESOLVED);
    assert_eq!(server.connections(), 2);
    assert!(
        rig.output
            .logs()
            .contains("unexpected Binary frame on json-negotiated connection")
    );
    rig.client.stop().await;
}

#[tokio::test]
async fn playback_feedback_honours_the_advertised_features() {
    let mut options = Options::new(policy(|_| Mode::Accept));
    options.welcome = Arc::new(|_, _| {
        format!(
            r#"{{"action":"welcome","protocol_version":3,"node":"node1","features":["{}"]}}"#,
            feature::PLAYBACK_FEEDBACK
        )
    });
    let server = Server::start(options).await;
    let rig = connected(&server).await;
    let _ = resolve(&rig.client, "r1", Duration::from_secs(10)).await;
    let playback_feedback = |kind: &'static str| Feedback {
        url: MEDIA.to_owned(),
        kind,
        ms_since_open: 1_200,
        delivered_height: Some(720),
        detail: Some("ignored".to_owned()),
        correlation_id: None,
        source_url: None,
        signals: None,
    };

    rig.client
        .send_playback_feedback(playback_feedback(feedback::CACHE_PLAY));
    rig.client
        .send_playback_feedback(playback_feedback(feedback::PLAYING));
    wait_until(
        || {
            server.record(|record| {
                record
                    .texts
                    .iter()
                    .any(|(_, value)| value["action"] == action::PLAYBACK_FEEDBACK)
            })
        },
        5_000,
        "feedback frame",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let frames: Vec<Value> = server.record(|record| {
        record
            .texts
            .iter()
            .filter(|(_, value)| value["action"] == action::PLAYBACK_FEEDBACK)
            .map(|(_, value)| value.clone())
            .collect()
    });
    assert_eq!(frames.len(), 1, "{frames:?}");
    let value = &frames[0];
    assert_eq!(value["kind"], feedback::PLAYING);
    assert_eq!(value["delivered_height"], 720);
    assert_eq!(value["ms_since_open"], 1_200);
    assert_eq!(value["correlation_id"], "r1");
    assert!(value.get("detail").is_none());
    assert_eq!(value["client_id"].as_str(), Some(rig.client.client_id()));
    rig.client.stop().await;
}

#[tokio::test]
async fn playback_feedback_is_sent_only_while_error_reports_are_on() {
    let mut options = Options::new(policy(|_| Mode::Accept));
    options.welcome = Arc::new(|_, _| {
        format!(
            r#"{{"action":"welcome","protocol_version":3,"node":"node1","features":["{}"]}}"#,
            feature::PLAYBACK_FEEDBACK
        )
    });
    let server = Server::start(options).await;
    let switch = vrcr_watchdog::reports::ReportsSwitch::default();
    let rig = client_for(&server, |config| config.reports = switch.clone());
    rig.client.start();
    wait_until(|| rig.client.is_connected(), 5_000, "mesh connected").await;
    let _ = resolve(&rig.client, "r1", Duration::from_secs(10)).await;
    let playback_feedback = |kind: &'static str, ms_since_open: i32| Feedback {
        url: MEDIA.to_owned(),
        kind,
        ms_since_open,
        delivered_height: Some(720),
        detail: None,
        correlation_id: None,
        source_url: None,
        signals: None,
    };
    let sent_feedback = || -> Vec<Value> {
        server.record(|record| {
            record
                .texts
                .iter()
                .filter(|(_, value)| value["action"] == action::PLAYBACK_FEEDBACK)
                .map(|(_, value)| value.clone())
                .collect()
        })
    };

    for kind in [
        feedback::PLAYING,
        feedback::LOAD_FAILURE,
        feedback::SILENT_STALL,
        feedback::OG_FAILED,
        feedback::CACHE_PLAY,
        feedback::RESOLVED_REJECTED,
    ] {
        rig.client
            .send_playback_feedback(playback_feedback(kind, 1));
    }
    let _ = resolve(&rig.client, "r2", Duration::from_secs(10)).await;
    assert_eq!(sent_feedback(), Vec::<Value>::new());

    switch.set_enabled(true);
    rig.client
        .send_playback_feedback(playback_feedback(feedback::PLAYING, 2));
    wait_until(|| !sent_feedback().is_empty(), 5_000, "feedback frame").await;

    switch.set_enabled(false);
    rig.client
        .send_playback_feedback(playback_feedback(feedback::PLAYING, 3));
    let _ = resolve(&rig.client, "r3", Duration::from_secs(10)).await;
    let frames = sent_feedback();
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0]["ms_since_open"], 2);
    rig.client.stop().await;
}
