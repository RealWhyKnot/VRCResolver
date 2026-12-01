use super::*;
use tokio::net::windows::named_pipe::ClientOptions;

#[tokio::test]
async fn a_missing_pipe_fails_at_once_without_a_retry() {
    let rig = Rig::new();
    let started = Instant::now();
    let output = rig
        .shim()
        .resolve_over_pipe(URL, Player::AvPro, None, None, false)
        .await;
    let elapsed = started.elapsed();
    assert_eq!(output.fallback_reason, Some(og_reason::PIPE_CONNECT_FAILED));
    let log = rig.log();
    assert!(log.contains("pipe connect ENOENT"), "{log}");
    assert!(!log.contains("pipe connect retry"), "{log}");
    assert!(elapsed < Duration::from_millis(750), "{elapsed:?}");
}

#[tokio::test]
async fn pipe_connect_reports_not_found_when_nothing_listens() {
    let name = format!("vrcresolver.test.{}", uuid::Uuid::new_v4().simple());
    let result = pipe::connect(&name, pipe::CONNECT_TIMEOUT).await;
    assert!(
        matches!(result, Err(pipe::ConnectError::NotFound)),
        "{result:?}"
    );
}

#[tokio::test]
async fn connect_retry_reaches_a_busy_watchdog_and_notifies_still_go_out() {
    let rig = Rig::new();
    let full = pipe::full_name(&rig.pipe_name);
    let busy = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&full)
        .expect("local test fixture operation must succeed");
    let hog = ClientOptions::new()
        .open(&full)
        .expect("local test fixture operation must succeed");
    busy.connect()
        .await
        .expect("local test fixture operation must succeed");
    let reply = r#"{"action":"fallback_native","id":"srv1","reason":"resolve_failed"}"#;
    let mut server = StubPipe::start(&rig.pipe_name, Some(reply), Duration::from_millis(1300));
    let mut shim = rig.shim();
    let output = shim
        .resolve_over_pipe(URL, Player::AvPro, None, None, false)
        .await;
    assert_eq!(
        output.fallback_reason,
        Some(og_reason::SERVER_FALLBACK_NATIVE)
    );
    assert_eq!(server.next_line().await["action"], "resolve");
    shim.notify_og_fallback(Some(URL), og_reason::SERVER_FALLBACK_NATIVE, 2000, None)
        .await;
    assert_eq!(server.next_line().await["action"], "og_fallback_notify");
    let log = rig.log();
    assert!(log.contains("pipe connect TIMED OUT"), "{log}");
    assert!(log.contains("pipe reconnect OK retry=1"), "{log}");
    drop((hog, busy));
}

#[tokio::test]
async fn gateway_sessions_follow_the_shims_caller_identity() {
    use vrcr_shared::trust_gateway;
    let rig = Rig::new();
    let target = "https://us1.vrcresolver.com/api/proxy/video.mp4?q=unity";
    let line = resolved_line(target);
    let mut server = StubPipe::start(&rig.pipe_name, Some(&line), Duration::ZERO);
    let state = rig.dir.path().join("state");
    std::fs::create_dir_all(&state).expect("state directory");
    std::fs::write(state.join("relay_port.txt"), "51234").expect("relay port");
    let mut previous = None;
    for _ in 0..2 {
        let before = rig.stdout.text().len();
        assert_eq!(
            rig.shim()
                .run(&strings(&["-f", "best[ext=mp4]", URL]))
                .await,
            0
        );
        let request = server.next_line().await;
        let output = rig.stdout.text();
        let emitted = output[before..].trim();
        let session = trust_gateway::session(emitted).expect("gateway session");
        assert_eq!(
            session,
            trust_gateway::session_id(request["id"].as_str().expect("caller id"))
        );
        assert_ne!(Some(&session), previous.as_ref());
        assert_eq!(
            trust_gateway::extract_target(emitted).as_deref(),
            Some(target)
        );
        previous = Some(session);
    }
}
