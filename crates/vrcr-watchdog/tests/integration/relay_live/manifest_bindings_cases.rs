use super::*;

pub(super) fn ranged_playlist(port: u16) -> String {
    format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n/api/proxy/review/root%20fixture%2f.ts?tag=%2b#discard\n#EXTINF:2,\nhttp://us2.vrcresolver.com:{port}/api/proxy/review/absolute.ts\n#EXTINF:2,\nseg.ts\n#EXT-X-ENDLIST\n"
    )
}

async fn origin(heads: Arc<Mutex<Vec<String>>>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("origin");
    let addr = listener.local_addr().expect("address");
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let heads = Arc::clone(&heads);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buffer = [0; 4096];
                while !head.windows(4).any(|part| part == b"\r\n\r\n") {
                    let count = socket.read(&mut buffer).await.expect("request");
                    if count == 0 {
                        return;
                    }
                    head.extend_from_slice(&buffer[..count]);
                }
                let head = String::from_utf8(head).expect("HTTP");
                heads.lock().expect("requests").push(head.clone());
                let path = head.split(' ').nth(1).expect("path");
                let revalidate = head.to_ascii_lowercase().contains("if-none-match:");
                let redirect = match path {
                    "/api/proxy/entry/index.m3u8" if revalidate => Some("abandoned/index.m3u8"),
                    "/api/proxy/entry/index.m3u8" => Some("a/index.m3u8"),
                    "/api/proxy/entry/second.m3u8" => Some("b/second.m3u8"),
                    "/api/proxy/entry/reload.m3u8" => Some("review/reload.m3u8"),
                    "/api/proxy/entry/variables.m3u8" => Some("review/variables.m3u8"),
                    "/api/proxy/review/query-redirect.m3u8" => {
                        Some("review/query-base.m3u8?root=%2Fapi%2Fproxy%2Freview%2Froot")
                    }
                    _ => None,
                };
                let (status, headers, body) = if let Some(target) = redirect {
                    (
                        302,
                        format!("Location: /api/proxy/{target}\r\n"),
                        String::new(),
                    )
                } else if path == "/api/proxy/review/ranged-redirect.m3u8" {
                    (
                        302,
                        format!(
                            "Location: http://us2.vrcresolver.com:{}/api/proxy/review/nested/variant.m3u8\r\n",
                            addr.port()
                        ),
                        String::new(),
                    )
                } else if path == "/api/proxy/review/nested/variant.m3u8"
                    && head.to_ascii_lowercase().contains("range: bytes=0-\r\n")
                {
                    let playlist = ranged_playlist(addr.port());
                    let len = playlist.len();
                    (
                        206,
                        format!(
                            "Content-Type: application/vnd.apple.mpegurl\r\nContent-Range: bytes 0-{}/{len}\r\nETag: \"range\"\r\nAccept-Ranges: bytes\r\n",
                            len - 1
                        ),
                        playlist,
                    )
                } else {
                    let manifest;
                    let body = match path {
                        "/api/proxy/a/index.m3u8" => Some(
                            "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin?q=fixture\"\n#EXTINF:2,\na.ts?q=fixture\n#EXT-X-ENDLIST\n",
                        ),
                        "/api/proxy/b/second.m3u8" => {
                            Some("#EXTM3U\n#EXTINF:2,\nb.ts\n#EXT-X-ENDLIST\n")
                        }
                        "/api/proxy/review/reload.m3u8" => Some(
                            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nreload-child.m3u8?q=fixture%2Fraw&_HLS_msn=3\n",
                        ),
                        "/api/proxy/review/reload-child.m3u8?q=fixture%2Fraw&_HLS_msn=7&_HLS_part=1&_HLS_skip=v2" => {
                            Some("media")
                        }
                        "/api/proxy/review/contracts.m3u8" => Some(
                            "#EXTM3U\n#EXT-X-VERSION:11\n#EXT-X-DEFINE:NAME=\"directory\",VALUE=\"nested/edge\"\n#EXT-X-DEFINE:NAME=\"suffix\",VALUE=\"edge\"\n#EXT-X-STREAM-INF:BANDWIDTH=1\naudit-media.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2\naudit-media.m3u8?q=fixture%2Fraw&_HLS_msn=3&token=fixt%75re+sign%2b~\n#EXT-X-STREAM-INF:BANDWIDTH=3\naudit-queryparam.m3u8?asset=fixture%2Dvalue\n#EXT-X-STREAM-INF:BANDWIDTH=4\nnested/variant.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=5\nranged-redirect.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=6\naudit-media.m3u8?q=%2f{$suffix}&_HLS_msn=3&q=fixt%75re+sign%2b~\n#EXT-X-STREAM-INF:BANDWIDTH=7\nreferences.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=8\nquery-redirect.m3u8\n",
                        ),
                        "/api/proxy/review/audit-media.m3u8"
                        | "/api/proxy/review/audit-media.m3u8?q=fixture%2Fraw&_HLS_msn=3&token=fixt%75re+sign%2b~"
                        | "/api/proxy/review/audit-media.m3u8?q=%2fedge&_HLS_msn=3&q=fixt%75re+sign%2b~"
                        | "/api/proxy/review/audit-media.m3u8?q=%2fedge&_HLS_msn=7&q=fixt%75re+sign%2b~&_HLS_part=1"
                        | "/api/proxy/review/audit-media.m3u8?_HLS_msn=7&_HLS_part=1"
                        | "/api/proxy/review/audit-media.m3u8?q=fixture%2Fraw&_HLS_msn=7&token=fixt%75re+sign%2b~&_HLS_part=1" => {
                            Some("reload")
                        }
                        "/api/proxy/review/audit-queryparam.m3u8?asset=fixture%2Dvalue" => Some(
                            "#EXTM3U\n#EXT-X-VERSION:11\n#EXT-X-DEFINE:IMPORT=\"directory\"\n#EXT-X-DEFINE:IMPORT=\"suffix\"\n#EXT-X-DEFINE:QUERYPARAM=\"asset\"\n#EXT-X-TARGETDURATION:2\n#EXT-X-MAP:URI=\"/api/proxy/review/root/init.mp4?token=%2bb%2f\"\n#EXTINF:2,\n{$directory}/{$asset}.ts?token=%2bb%2f&name=%2f{$asset}&import=%2f{$suffix}\n#EXT-X-ENDLIST\n",
                        ),
                        "/api/proxy/review/references.m3u8?invalid=1" => Some(
                            "#EXTM3U\n#EXT-X-VERSION:11\n#EXT-X-STREAM-INF:BANDWIDTH=1\n{$undefined}/broken.m3u8\n",
                        ),
                        "/api/proxy/review/references.m3u8" => {
                            manifest = format!(
                                "#EXTM3U\n#EXT-X-VERSION:11\n#EXT-X-DEFINE:NAME=\"origin\",VALUE=\"http://us1.vrcresolver.com:{}/api/proxy/review/root\"\n#EXT-X-DEFINE:NAME=\"unsafe\",VALUE=\"https://foreign.example/never\"\n#EXT-X-MAP:URI=\"http://us1.vrcresolver.com:{}/api/proxy/review/root/init.mp4?a=%26amp%3B&amp;b=two\"\n#EXTINF:2,\n{{$origin}}/variable.ts?q=%2f\n#EXTINF:2,\nhttp://us1.vrcresolver.com:{}/api/proxy/review/root/escaped.ts?a=one&amp;b=two\n#EXTINF:2,\n{{$unsafe}}/foreign.ts\n",
                                addr.port(),
                                addr.port(),
                                addr.port()
                            );
                            Some(manifest.as_str())
                        }
                        "/api/proxy/review/query-base.m3u8?root=%2Fapi%2Fproxy%2Freview%2Froot" => {
                            Some(
                                "#EXTM3U\n#EXT-X-VERSION:11\n#EXT-X-DEFINE:QUERYPARAM=\"root\"\n#EXTINF:2,\n{$root}/query.ts?v=%2b\n",
                            )
                        }
                        "/api/proxy/review/root/query.ts?v=%2b" => Some("query root"),
                        "/api/proxy/review/root/init.mp4?a=%26amp%3B&b=two" => Some("escaped map"),
                        "/api/proxy/review/root/variable.ts?q=%2f" => Some("absolute variable"),
                        "/api/proxy/review/root/escaped.ts?a=one&b=two" => Some("escaped line"),
                        "/api/proxy/review/root/init.mp4?token=%2bb%2f" => Some("init"),
                        "/api/proxy/review/nested/edge/fixture-value.ts?token=%2bb%2f&name=%2ffixture-value&import=%2fedge" => {
                            Some("variable segment")
                        }
                        "/api/proxy/review/nested/variant.m3u8" => {
                            manifest = ranged_playlist(addr.port());
                            Some(manifest.as_str())
                        }
                        "/api/proxy/review/root%20fixture%2f.ts?tag=%2b" => Some("root segment"),
                        "/api/proxy/review/absolute.ts" => Some("absolute segment"),
                        "/api/proxy/review/nested/seg.ts" => Some("nested segment"),
                        "/api/proxy/review/variables.m3u8" => Some(
                            "#EXTM3U\n#EXT-X-VERSION:8\n#EXT-X-DEFINE:NAME=\"asset\",VALUE=\"variant\"\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"audio\",URI=\"{$asset}.m3u8?q=fixture%2Fraw\"\n#EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"a\"\n{$asset}.m3u8?q=fixture%2Fraw\n",
                        ),
                        "/api/proxy/review/variant.m3u8?q=fixture%2Fraw" => Some("media"),
                        "/api/proxy/a/a.ts?q=fixture"
                        | "/api/proxy/a/init.mp4"
                        | "/api/proxy/a/key.bin?q=fixture"
                        | "/api/proxy/b/b.ts" => Some("media"),
                        "/api/proxy/abandoned/index.m3u8" => {
                            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: 100\r\n\r\n").await.expect("held headers");
                            let _ = socket.read(&mut buffer).await;
                            return;
                        }
                        _ => None,
                    };
                    let content = if path
                        .split('?')
                        .next()
                        .is_some_and(|path| path.ends_with("m3u8"))
                    {
                        "application/vnd.apple.mpegurl"
                    } else {
                        "application/octet-stream"
                    };
                    (
                        if body.is_some() { 200 } else { 404 },
                        format!("Content-Type: {content}\r\n"),
                        body.unwrap_or_default().to_owned(),
                    )
                };
                let reply = format!(
                    "HTTP/1.1 {status} Fixture\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.expect("response");
                socket.shutdown().await.expect("shutdown");
            });
        }
    });
    (addr, task)
}

fn children(manifest: &[u8], path: &str) -> Vec<String> {
    let body = std::str::from_utf8(manifest).expect("playlist");
    body.lines()
        .filter_map(|line| {
            if let Some((_, uri)) = line.split_once("URI=\"") {
                uri.split('"').next()
            } else if !line.starts_with('#') && !line.is_empty() {
                Some(line)
            } else {
                None
            }
        })
        .map(|uri| local_child(path, uri))
        .collect()
}

async fn preserves_delivered_children(cancel: bool) {
    let (addr, origin) = origin(Arc::default()).await;
    let upstream =
        ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", addr)]).expect("upstream");
    let (dependencies, _, _) = dependencies(Arc::new(upstream), &Capture::default());
    let server = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .expect("relay");
    let entry = format!(
        "http://us1.vrcresolver.com:{}/api/proxy/entry/index.m3u8",
        addr.port()
    );
    let path = play("bindings", "index.m3u8", &entry);
    let mut client = Connection::open(server.port()).await;
    let first = client.get(&path).await;
    assert_eq!((first.status, first.complete), (200, true));
    let original = children(&first.body, &path);
    assert_eq!(original.len(), 3);
    for child in &original {
        assert_eq!(client.get(child).await.body, b"media");
    }
    if cancel {
        let mut abandoned = Connection::open(server.port()).await;
        abandoned
            .send("GET", &path, &[("If-None-Match", "\"a\"")])
            .await;
        assert!(
            abandoned
                .line()
                .await
                .expect("status")
                .starts_with("HTTP/1.1 200")
        );
        while !abandoned.line().await.expect("header").is_empty() {}
        drop(abandoned);
        assert!(eventually(|| server.in_flight() == 0, WITHIN).await);
    } else {
        let target = entry.replace("index.m3u8", "second.m3u8");
        let second_path = play("bindings", "second.m3u8", &target);
        let second = client.get(&second_path).await;
        assert_eq!((second.status, second.complete), (200, true));
        let second = children(&second.body, &second_path);
        assert_eq!(second.len(), 1);
        assert_eq!(client.get(&second[0]).await.body, b"media");
    }
    for child in &original {
        let reply = client.get(child).await;
        assert_eq!(
            (reply.status, reply.body, reply.complete),
            (200, b"media".to_vec(), true),
            "{child}"
        );
    }
    server.stop().await;
    origin.abort();
}

#[tokio::test]
async fn canceled_redirect_keeps_delivered_playlist_children() {
    preserves_delivered_children(true).await;
}

#[tokio::test]
async fn redirected_playlists_under_one_local_prefix_keep_their_children() {
    preserves_delivered_children(false).await;
}

async fn dynamic_children(file: &str, variable: bool) {
    for directory in ["review", "entry"] {
        let (addr, origin) = origin(Arc::default()).await;
        let upstream = ReqwestUpstream::with_overrides(tls(), &[("us1.vrcresolver.com", addr)])
            .expect("upstream");
        let (dependencies, _, _) = dependencies(Arc::new(upstream), &Capture::default());
        let server = RelayServer::start(RelayConfig::http(0), dependencies)
            .await
            .expect("relay");
        let target = format!(
            "http://us1.vrcresolver.com:{}/api/proxy/{directory}/{file}.m3u8",
            addr.port()
        );
        let path = play("dynamic", "index.m3u8", &target);
        let mut client = Connection::open(server.port()).await;
        let master = client.get(&path).await;
        assert_eq!((master.status, master.complete), (200, true));
        let body = String::from_utf8(master.body).expect("master");
        let body = if variable {
            assert!(body.contains("#EXT-X-DEFINE:NAME=\"asset\",VALUE=\"variant\""));
            body
        } else {
            body
        };
        let children = children(body.as_bytes(), &path);
        assert_eq!(children.len(), if variable { 2 } else { 1 });
        for mut child in children {
            if !variable {
                child.push_str("&_HLS_msn=7&_HLS_part=1&_HLS_skip=v2");
            }
            let reply = client.get(&child).await;
            assert_eq!(
                (reply.status, reply.body, reply.complete),
                (200, b"media".to_vec(), true)
            );
        }
        server.stop().await;
        origin.abort();
    }
}

#[tokio::test]
async fn emitted_playlists_forward_player_reload_directives() {
    dynamic_children("reload", false).await;
}

#[tokio::test]
async fn emitted_uri_lines_and_attributes_preserve_player_variable_substitution() {
    dynamic_children("variables", true).await;
}

pub(super) async fn with_contract_master(
    test: impl AsyncFnOnce(&mut Connection, Vec<String>),
) -> Vec<String> {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let (addr, origin) = origin(Arc::clone(&heads)).await;
    let upstream = ReqwestUpstream::with_overrides(
        tls(),
        &[("us1.vrcresolver.com", addr), ("us2.vrcresolver.com", addr)],
    )
    .expect("upstream");
    let (dependencies, _, _) = dependencies(Arc::new(upstream), &Capture::default());
    let server = RelayServer::start(RelayConfig::http(0), dependencies)
        .await
        .expect("relay");
    let target = format!(
        "http://us1.vrcresolver.com:{}/api/proxy/review/contracts.m3u8",
        addr.port()
    );
    let path = play("contracts", "master.m3u8", &target);
    let mut client = Connection::open(server.port()).await;
    let master = client.get(&path).await;
    assert_eq!((master.status, master.complete), (200, true));
    assert!(
        std::str::from_utf8(&master.body)
            .expect("master")
            .contains("#EXT-X-DEFINE:NAME=\"directory\",VALUE=\"nested/edge\"")
    );
    let children = children(&master.body, &path);
    assert_eq!(children.len(), 8);
    test(&mut client, children).await;
    server.stop().await;
    origin.abort();
    std::mem::take(&mut *heads.lock().expect("requests"))
}

fn request_target(url: &Url) -> String {
    url[url::Position::BeforePath..url::Position::AfterQuery].to_owned()
}

async fn reload_from_player(child_index: usize, upstream_query: &str, reload_query: &str) {
    let requests = with_contract_master(async |client, children| {
        let child = children[child_index]
            .replace("%7B$suffix%7D", "edge")
            .replace("{$suffix}", "edge");
        let initial = client.get(&child).await;
        assert_eq!(
            (initial.status, initial.complete, initial.body.as_slice()),
            (200, true, b"reload".as_slice())
        );
        let mut reload = Url::parse(&format!("http://localhost{child}")).expect("child URL");
        let mut fields = reload.query_pairs().into_owned().collect::<Vec<_>>();
        if let Some((_, msn)) = fields.iter_mut().find(|(key, _)| key == "_HLS_msn") {
            *msn = "7".to_owned();
        } else {
            fields.push(("_HLS_msn".to_owned(), "7".to_owned()));
        }
        reload
            .query_pairs_mut()
            .clear()
            .extend_pairs(fields)
            .append_pair("_HLS_part", "1");
        let reply = client.get(&request_target(&reload)).await;
        assert_eq!(
            (reply.status, reply.complete, reply.body.as_slice()),
            (200, true, b"reload".as_slice())
        );
    })
    .await;
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[1].lines().next(),
        Some(format!("GET /api/proxy/review/audit-media.m3u8{upstream_query} HTTP/1.1").as_str())
    );
    assert_eq!(
        requests[2].lines().next(),
        Some(format!("GET /api/proxy/review/audit-media.m3u8{reload_query} HTTP/1.1").as_str())
    );
}

#[tokio::test]
async fn queryless_child_accepts_player_reload_query() {
    reload_from_player(0, "", "?_HLS_msn=7&_HLS_part=1").await;
}

#[tokio::test]
async fn player_reserialization_keeps_original_upstream_query_bytes() {
    reload_from_player(
        1,
        "?q=fixture%2Fraw&_HLS_msn=3&token=fixt%75re+sign%2b~",
        "?q=fixture%2Fraw&_HLS_msn=7&token=fixt%75re+sign%2b~&_HLS_part=1",
    )
    .await;
}

#[tokio::test]
async fn playlist_url_exposes_queryparam_for_segment_substitution() {
    let requests = with_contract_master(async |client, children_paths| {
        let path = &children_paths[2];
        let playlist = client.get(path).await;
        assert_eq!((playlist.status, playlist.complete), (200, true));
        let url = Url::parse(&format!("http://localhost{path}")).expect("playlist URL");
        let (name, value) = url
            .query_pairs()
            .find(|(key, _)| key == "asset")
            .expect("playlist variable in query");
        assert_eq!(value, "fixture-value");
        let body = String::from_utf8(playlist.body).expect("playlist");
        assert!(body.contains("#EXT-X-DEFINE:QUERYPARAM=\"asset\""));
        assert!(body.contains("#EXT-X-DEFINE:IMPORT=\"directory\""));
        let body = body
            .replace(&format!("{{${name}}}"), &value)
            .replace("{$directory}", "nested/edge")
            .replace("{$suffix}", "edge");
        let media = children(body.as_bytes(), path);
        let [initialization, segment] = media.as_slice() else {
            panic!("expected init and media URLs");
        };
        let reply = client.get(initialization).await;
        assert_eq!(
            (reply.status, reply.complete, reply.body.as_slice()),
            (200, true, b"init".as_slice())
        );
        let mut segment = Url::parse(&format!("http://localhost{segment}")).expect("segment URL");
        let fields = segment.query_pairs().into_owned().collect::<Vec<_>>();
        segment.query_pairs_mut().clear().extend_pairs(fields);
        let reply = client.get(&request_target(&segment)).await;
        assert_eq!(
            (reply.status, reply.complete, reply.body.as_slice()),
            (200, true, b"variable segment".as_slice())
        );
        let outside = local_child(path, "../../../outside.ts");
        assert_eq!(client.get(&outside).await.status, 403);
    })
    .await;
    assert_eq!(requests.len(), 4);
    assert!(requests[1].starts_with(
        "GET /api/proxy/review/audit-queryparam.m3u8?asset=fixture%2Dvalue HTTP/1.1\r\n"
    ));
    assert!(
        requests[2].starts_with("GET /api/proxy/review/root/init.mp4?token=%2bb%2f HTTP/1.1\r\n")
    );
    assert!(requests[3].starts_with(
        "GET /api/proxy/review/nested/edge/fixture-value.ts?token=%2bb%2f&name=%2ffixture-value&import=%2fedge HTTP/1.1\r\n"
    ));
}

#[tokio::test]
async fn playback_contract_player_reload_preserves_signed_bytes_after_expansion() {
    reload_from_player(
        5,
        "?q=%2fedge&_HLS_msn=3&q=fixt%75re+sign%2b~",
        "?q=%2fedge&_HLS_msn=7&q=fixt%75re+sign%2b~&_HLS_part=1",
    )
    .await;
}

async fn reference_manifest(client: &mut Connection, path: &str) -> String {
    let playlist = client.get(path).await;
    assert_eq!((playlist.status, playlist.complete), (200, true));
    String::from_utf8(playlist.body).expect("reference playlist")
}

#[tokio::test]
async fn playback_contract_absolute_variable_resolves_before_binding() {
    let requests = with_contract_master(async |client, paths| {
        let path = &paths[6];
        let body = reference_manifest(client, path).await;
        let (_, origin) = body
            .split_once("NAME=\"origin\",VALUE=\"")
            .expect("origin definition");
        let origin = origin.split('"').next().expect("origin value");
        let body = body.replace("{$origin}", origin);
        let line = body
            .lines()
            .find(|line| !line.starts_with('#'))
            .expect("absolute variable");
        let reply = client.get(&local_child(path, line)).await;
        assert_eq!(
            (reply.status, reply.complete, reply.body.as_slice()),
            (200, true, b"absolute variable".as_slice())
        );
        let foreign = body.lines().last().expect("foreign reference");
        assert_eq!(
            foreign.replace("{$unsafe}", "https://foreign.example/never"),
            "https://foreign.example/never/foreign.ts"
        );
    })
    .await;
    assert_eq!(requests.len(), 3);
    assert!(requests[2].starts_with("GET /api/proxy/review/root/variable.ts?q=%2f HTTP/1.1"));
}

#[tokio::test]
async fn undefined_variable_is_left_for_the_player_to_reject() {
    let requests = with_contract_master(async |client, paths| {
        let path = &paths[6];
        let body = reference_manifest(client, &format!("{path}?invalid=1")).await;
        assert_eq!(body.lines().last(), Some("{$undefined}/broken.m3u8"));
    })
    .await;
    assert_eq!(requests.len(), 2);
}

#[tokio::test]
async fn playback_contract_escaped_references_decode_entities_once() {
    let requests = with_contract_master(async |client, paths| {
        let path = &paths[6];
        let body = reference_manifest(client, path).await;
        let (_, quoted) = body.split_once("#EXT-X-MAP:URI=\"").expect("map URI");
        let line = body
            .lines()
            .find(|line| line.contains("escaped.ts"))
            .expect("segment URI");
        for (uri, expected) in [
            (
                quoted.split('"').next().expect("quoted URI"),
                b"escaped map".as_slice(),
            ),
            (line, b"escaped line".as_slice()),
        ] {
            let reply = client.get(&local_child(path, uri)).await;
            assert_eq!(
                (reply.status, reply.complete, reply.body.as_slice()),
                (200, true, expected)
            );
        }
    })
    .await;
    assert_eq!(requests.len(), 4);
}

#[tokio::test]
async fn redirected_query_variable_uses_effective_playlist_query() {
    let requests = with_contract_master(async |client, paths| {
        let path = &paths[7];
        let body = reference_manifest(client, path).await;
        assert!(body.contains("#EXT-X-DEFINE:NAME=\"root\",VALUE=\"/api/proxy/review/root\""));
        let segment = &children(body.as_bytes(), path)[0];
        let reply = client.get(segment).await;
        assert_eq!(
            (reply.status, reply.complete, reply.body.as_slice()),
            (200, true, b"query root".as_slice())
        );
    })
    .await;
    assert_eq!(requests.len(), 4);
    assert!(requests[3].starts_with("GET /api/proxy/review/root/query.ts?v=%2b HTTP/1.1"));
}
