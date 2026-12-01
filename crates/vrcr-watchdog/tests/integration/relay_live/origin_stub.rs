use super::*;

pub(super) fn upstream_url(mode: &str, file: &str) -> String {
    format!("https://us1.vrcresolver.com/api/proxy/{mode}/{file}")
}

pub(super) fn play(id: &str, file: &str, target: &str) -> String {
    format!(
        "/play/{id}/{file}?target={}",
        encode_target_parameter(target)
    )
}

pub(super) fn local_child(playlist: &str, reference: &str) -> String {
    let base = Url::parse(&format!("http://localhost{playlist}")).expect("local playlist URL");
    let child = base.join(reference).expect("child URL");
    assert_eq!(child.origin(), base.origin());
    child[url::Position::BeforePath..url::Position::AfterQuery].to_owned()
}

pub(super) struct Stub {
    pub(super) addr: SocketAddr,
    pub(super) heads: Arc<Mutex<Vec<String>>>,
}

pub(super) async fn stub_origin() -> Stub {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|error| panic!("{error}"));
    let heads = Arc::new(Mutex::new(Vec::new()));
    let log = std::sync::Arc::clone(&heads);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let log = std::sync::Arc::clone(&log);
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buffer.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(count) => buffer.extend_from_slice(&chunk[..count]),
                    }
                }
                let head = String::from_utf8_lossy(&buffer).into_owned();
                let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
                let request_headers = head.to_ascii_lowercase();
                let has_range = request_headers.contains("\r\nrange: bytes=0-");
                let revalidate = request_headers.contains("\r\nif-none-match: \"fixture\"\r\n");
                let is_head = head.starts_with("HEAD ");
                log.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(head);
                let port = addr.port();
                let reply = match path.as_str() {
                    "/api/proxy/video.mp4?q=startup-fixture" if !is_head => b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/api/proxy/video.mp4?q=collision-fixture" if revalidate => b"HTTP/1.1 304 Not Modified\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\n".to_vec(),
                    "/api/proxy/video.mp4?q=startup-fixture" | "/api/proxy/video.mp4?q=healthy-fixture" | "/api/proxy/video.mp4?q=collision-fixture" => {
                        let mut reply = if has_range {
                            b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-99/5000\r\nContent-Length: 100\r\n".to_vec()
                        } else {
                            b"HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n".to_vec()
                        };
                        reply.extend_from_slice(b"Content-Type: video/mp4\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\n");
                        if !is_head {
                            reply.extend(std::iter::repeat_n(b'r', if has_range { 100 } else { 5000 }));
                        }
                        reply
                    }
                    "/api/proxy/redirect/index.m3u8" => b"HTTP/1.1 302 Found\r\nLocation: /api/proxy/hls/index.m3u8\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/api/proxy/redirect/outside.m3u8" => b"HTTP/1.1 302 Found\r\nLocation: /cdn/live/index.m3u8\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/cdn/live/index.m3u8" => {
                        let body = b"#EXTM3U\n#EXTINF:2,\nsegment.ts\n#EXT-X-ENDLIST\n";
                        let mut reply = format!("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
                        reply.extend_from_slice(body);
                        reply
                    }
                    "/cdn/live/segment.ts" => b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: 7\r\nConnection: close\r\n\r\nsegment".to_vec(),
                    "/api/proxy/hls/index.m3u8" if revalidate => b"HTTP/1.1 304 Not Modified\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\n".to_vec(),
                    "/api/proxy/hls/index.m3u8" => {
                        let full = b"#EXTM3U\n#EXTINF:2,\nseg.ts?q=fixture\n#EXT-X-ENDLIST\n";
                        let range = if is_head {
                            None
                        } else if request_headers.contains("\r\nrange: bytes=0-15\r\n") {
                            Some(0..16)
                        } else if request_headers.contains("\r\nrange: bytes=16-\r\n") {
                            Some(16..full.len())
                        } else if request_headers.contains("\r\nrange: bytes=0-\r\n") {
                            Some(0..full.len())
                        } else {
                            None
                        };
                        let body = range.clone().map_or(full.as_slice(), |range| &full[range]);
                        let mut reply = if let Some(range) = range {
                            format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\n", range.start, range.end - 1, full.len()).into_bytes()
                        } else {
                            b"HTTP/1.1 200 OK\r\n".to_vec()
                        };
                        reply.extend_from_slice(format!("Content-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nETag: \"fixture\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", body.len()).as_bytes());
                        if !is_head {
                            reply.extend_from_slice(body);
                        }
                        reply
                    }
                    "/api/proxy/hls/seg.ts?q=fixture" => b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: 5\r\nConnection: close\r\n\r\nmedia".to_vec(),
                    "/api/proxy/full/video.mp4" => {
                        let mut bytes = b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 50000\r\nConnection: close\r\n\r\n".to_vec();
                        bytes.extend(std::iter::repeat_n(b'o', 50000));
                        bytes
                    }
                    "/api/proxy/redirect/x.ts" => format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/api/proxy/full/video.mp4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .into_bytes(),
                    "/api/proxy/hop/x.ts" => format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://us1.vrcresolver.com:{port}/api/proxy/full/video.mp4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .into_bytes(),
                    _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                };
                let _ = stream.write_all(&reply).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    Stub { addr, heads }
}
