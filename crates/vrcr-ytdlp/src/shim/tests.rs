#[cfg(windows)]
#[tokio::test]
async fn pipe_unavailable_resets_to_false_on_successful_reconnect() {
    use tokio::net::windows::named_pipe::ServerOptions;
    use vrcr_shared::wire::{Player, og_reason};

    use super::{Shim, ShimConfig};
    use crate::pipe;

    let directory = tempfile::TempDir::new().expect("tempdir");
    let pipe_name = format!("vrcresolver.test.{}", uuid::Uuid::new_v4().simple());
    let config = ShimConfig {
        pipe_name: pipe_name.clone(),
        state_root: directory.path().join("state"),
        executable_directory: directory.path().to_path_buf(),
        vrc_tools_dir: None,
        log_path: None,
        version: "test".to_owned(),
    };
    let mut shim = Shim::new(config, Box::new(Vec::new()), Box::new(Vec::new()));

    let missing = shim
        .resolve_over_pipe(
            "https://virtualfilm.institute/watch?v=reconnect",
            Player::AvPro,
            None,
            None,
            false,
        )
        .await;
    assert_eq!(
        missing.fallback_reason,
        Some(og_reason::PIPE_CONNECT_FAILED)
    );
    assert!(shim.pipe_unavailable);

    let full_name = pipe::full_name(&pipe_name);
    let server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&full_name)
        .expect("pipe server");
    let task = tokio::spawn(async move {
        let mut server = server;
        server.connect().await.expect("connect");
        let _ = pipe::read_line(&mut server).await.expect("read request");
        pipe::send_frame(
            &mut server,
            b"{\"action\":\"resolved\",\"id\":\"r1\",\"url\":\"https://cdn.example/video.mp4\"}\n",
        )
        .await
        .expect("send response");
    });

    let recovered = shim
        .resolve_over_pipe(
            "https://virtualfilm.institute/watch?v=reconnect",
            Player::AvPro,
            None,
            None,
            false,
        )
        .await;
    task.await.expect("pipe server task");
    assert_eq!(
        recovered.url.as_deref(),
        Some("https://cdn.example/video.mp4")
    );
    assert!(!shim.pipe_unavailable);
}
