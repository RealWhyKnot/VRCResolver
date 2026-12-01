use super::*;

#[tokio::test]
async fn resolved_mesh_answers_are_cached_for_the_next_ask() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = Arc::new(ResolveCache::new(
        dir.path().join("resolve_cache.json"),
        vrcr_watchdog::clock::system(),
        Log::disabled(),
    ));
    let mesh = FakeMesh::connected(vec![resolved_step()]);
    let ipc = Ipc::builder(
        std::sync::Arc::clone(&mesh),
        Console::sink(),
        Log::disabled(),
    )
    .cache(std::sync::Arc::clone(&cache))
    .build();
    assert_eq!(ask(&ipc, UNITY_720).await["url"], MESH_MEDIA);
    assert_eq!(cache.count(), 1);
    let again = ask(&ipc, &UNITY_720.replace("probe1", "second")).await;
    assert_eq!(again["url"], MESH_MEDIA);
    assert_eq!(again["id"], "second");
    assert_eq!(mesh.resolves().len(), 1);
}

#[tokio::test]
async fn cache_hits_require_the_same_media_selection_profile() {
    let dir = TempDir::new().expect("cache directory");
    let cache = Arc::new(ResolveCache::new(
        dir.path().join("resolve_cache.json"),
        vrcr_watchdog::clock::system(),
        Log::disabled(),
    ));
    let tokens = [
        "english",
        "french",
        "codecs",
        "protocols",
        "channels",
        "highest",
    ];
    let mesh = FakeMesh::connected(
        tokens
            .into_iter()
            .map(|token| {
                Step::Raw(Box::new(ResolveResponse {
                    action: action::RESOLVED.to_owned(),
                    url: Some(format!(
                        "https://us1.vrcresolver.com/api/proxy/video.mp4?q={token}"
                    )),
                    ..ResolveResponse::default()
                }))
            })
            .collect(),
    );
    let ipc = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
        .cache(Arc::clone(&cache))
        .build();
    let profile = serde_json::json!({
        "action": "resolve", "id": "english", "url": URL, "player": "unity",
        "maxHeight": 720, "audio_lang": "en", "accept_codecs": ["h264", "aac"],
        "accept_protocols": ["http"], "max_audio_channels": 2, "prefer_highest": false
    });
    let english = ask(&ipc, &profile.to_string()).await;
    assert!(
        english["url"]
            .as_str()
            .is_some_and(|url| url.ends_with("q=english"))
    );
    let mut same = profile.clone();
    same["id"] = "same".into();
    same["accept_codecs"] = serde_json::json!(["aac", "h264"]);
    same["wrapper_deadline_ms"] = 15_000.into();
    let hit = ask(&ipc, &same.to_string()).await;
    assert_eq!(hit["url"], english["url"]);
    assert_eq!(hit["id"], "same");
    assert_eq!(mesh.resolves().len(), 1);

    for (field, value, token) in [
        ("audio_lang", "fr".into(), "french"),
        ("accept_codecs", serde_json::json!(["h264"]), "codecs"),
        ("accept_protocols", serde_json::json!(["hls"]), "protocols"),
        ("max_audio_channels", 6.into(), "channels"),
        ("prefer_highest", true.into(), "highest"),
    ] {
        let mut changed = profile.clone();
        changed[field] = value;
        changed["id"] = token.into();
        let reply = ask(&ipc, &changed.to_string()).await;
        assert!(
            reply["url"]
                .as_str()
                .is_some_and(|url| url.ends_with(token)),
            "{field} reused a different profile"
        );
    }
    let requests = mesh.resolves();
    assert_eq!(requests.len(), tokens.len());
    assert_eq!(requests[1].extra["audio_lang"], "fr");
    assert_eq!(cache.count(), tokens.len());
}
