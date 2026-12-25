use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::Role;
use vrcr_shared::wire::SUBPROTOCOL_V3;

use super::super::connect::{Io, Opened};
use super::super::{Attempt, lock};
use super::*;

struct FailWriteStream;

impl AsyncRead for FailWriteStream {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Pending
    }
}

impl AsyncWrite for FailWriteStream {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "simulated send error",
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn client_hello_failure_clears_current_and_ends_attempt_without_link() {
    let dir = TempDir::new().expect("tempdir");
    let output = Capture::default();
    let console = Console::new(Box::new(output.clone()), Style::plain(), String::new);
    let log_path = dir.path().join("watchdog.log");
    console.tee_to(Log::to_file(&log_path));
    let config = Config::new(dir.path(), "test");
    let client = MeshClient::new(
        config,
        console,
        Log::to_file(&log_path),
        Arc::new(Stats::new(SystemTime::now())),
    );
    client.inner.prepare_welcome_state(PROXY_HOST);
    let stream: Box<dyn Io> = Box::new(FailWriteStream);
    let socket = WebSocketStream::from_partially_read(stream, Vec::new(), Role::Client, None).await;
    let mut shutdown = client.inner.shutdown.subscribe();
    let outcome = client
        .inner
        .run_opened(
            &mut shutdown,
            Opened {
                socket,
                subprotocol: Some(SUBPROTOCOL_V3.to_owned()),
            },
        )
        .await;
    assert!(matches!(outcome, Attempt::Ended(None)));
    assert!(lock(&client.inner.current).is_none());
    assert!(!client.is_connected());
    assert!(
        std::fs::read_to_string(&log_path)
            .unwrap_or_default()
            .contains("client_hello send failed")
    );
}

#[test]
fn upgrade_response_accepts_v5_v4_native_and_v3_only() {
    use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
    use vrcr_shared::wire::{SUBPROTOCOL_V4_NATIVE, SUBPROTOCOL_V5};

    use crate::mesh::connect::check_upgrade_response;

    let key = "dGhlIHNhbXBsZSBub25jZQ==";
    let accept = derive_accept_key(key.as_bytes());
    let check = |selected: Option<&str>| {
        let header = selected.map_or(String::new(), |value| {
            format!("Sec-WebSocket-Protocol: {value}\r\n")
        });
        let head = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n{header}\r\n"
        );
        check_upgrade_response(&head, key)
    };
    assert_eq!(
        check(Some(SUBPROTOCOL_V5)),
        Ok(Some(SUBPROTOCOL_V5.to_owned()))
    );
    assert_eq!(
        check(Some(SUBPROTOCOL_V4_NATIVE)),
        Ok(Some(SUBPROTOCOL_V4_NATIVE.to_owned()))
    );
    assert_eq!(
        check(Some(SUBPROTOCOL_V3)),
        Ok(Some(SUBPROTOCOL_V3.to_owned()))
    );
    assert_eq!(check(None), Ok(None));
    assert!(check(Some("unknown-v9")).is_err());
}

#[tokio::test]
async fn going_away_close_reconnects_quietly_without_flashing_disconnect() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    let dir = TempDir::new().expect("tempdir");
    let output = Capture::default();
    let console = Console::new(Box::new(output.clone()), Style::plain(), String::new);
    let log_path = dir.path().join("watchdog.log");
    console.tee_to(Log::to_file(&log_path));
    let mut config = Config::new(dir.path(), "test");
    config.welcome_timeout = Duration::from_millis(20);
    let client = MeshClient::new(
        config,
        console,
        Log::to_file(&log_path),
        Arc::new(Stats::new(SystemTime::now())),
    );
    client.inner.prepare_welcome_state(PROXY_HOST);

    let (client_io, server_io) = tokio::io::duplex(65536);
    let client_stream: Box<dyn Io> = Box::new(client_io);
    let socket =
        WebSocketStream::from_partially_read(client_stream, Vec::new(), Role::Client, None).await;
    let mut server_ws =
        WebSocketStream::from_partially_read(server_io, Vec::new(), Role::Server, None).await;
    let server_task = tokio::spawn(async move {
        let welcome = serde_json::json!({
            "action": "welcome",
            "protocol_version": 3,
            "node": "iad1",
            "features": ["first_party"],
        })
        .to_string();
        let _ = server_ws.send(Message::Text(welcome.into())).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        let _ = server_ws
            .send(Message::Close(Some(CloseFrame {
                code: CloseCode::Away,
                reason: "server draining".into(),
            })))
            .await;
    });

    let mut shutdown = client.inner.shutdown.subscribe();
    let outcome = client
        .inner
        .run_opened(
            &mut shutdown,
            Opened {
                socket,
                subprotocol: None,
            },
        )
        .await;
    server_task.await.expect("server task");
    assert!(matches!(outcome, Attempt::Ended(Some(_))));
    let shown = output.text();
    assert!(
        !shown.contains("Lost the connection to the server"),
        "clean 1001 handoff should not flash disconnect notice: {shown}"
    );
    assert!(
        std::fs::read_to_string(&log_path)
            .unwrap_or_default()
            .contains("server handoff (close code=1001 reason=server draining)")
    );

    client.inner.console_connected();
    let after_reconnect = output.text();
    assert!(
        !after_reconnect.contains("Connected again after"),
        "seamless handoff reconnect should not print outage duration: {after_reconnect}"
    );

    client
        .inner
        .quiet_handoff
        .store(true, std::sync::atomic::Ordering::SeqCst);
    client.inner.report_failure("simulated reconnect failure");
    assert!(
        output.text().contains("Lost the connection to the server"),
        "if reconnect fails after 1001, disconnect notice must appear"
    );
}

#[tokio::test]
async fn clean_non_1001_close_logs_code_and_reason_and_alerts_user() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    let dir = TempDir::new().expect("tempdir");
    let output = Capture::default();
    let console = Console::new(Box::new(output.clone()), Style::plain(), String::new);
    let log_path = dir.path().join("watchdog.log");
    console.tee_to(Log::to_file(&log_path));
    let mut config = Config::new(dir.path(), "test");
    config.welcome_timeout = Duration::from_millis(20);
    let client = MeshClient::new(
        config,
        console,
        Log::to_file(&log_path),
        Arc::new(Stats::new(SystemTime::now())),
    );
    client.inner.prepare_welcome_state(PROXY_HOST);

    let (client_io, server_io) = tokio::io::duplex(65536);
    let client_stream: Box<dyn Io> = Box::new(client_io);
    let socket =
        WebSocketStream::from_partially_read(client_stream, Vec::new(), Role::Client, None).await;
    let mut server_ws =
        WebSocketStream::from_partially_read(server_io, Vec::new(), Role::Server, None).await;
    let server_task = tokio::spawn(async move {
        let _ = server_ws
            .send(Message::Close(Some(CloseFrame {
                code: CloseCode::Size,
                reason: "message too big".into(),
            })))
            .await;
    });

    let mut shutdown = client.inner.shutdown.subscribe();
    let _ = client
        .inner
        .run_opened(
            &mut shutdown,
            Opened {
                socket,
                subprotocol: None,
            },
        )
        .await;
    server_task.await.expect("server task");
    assert!(output.text().contains("Lost the connection to the server"));
    assert!(
        std::fs::read_to_string(&log_path)
            .unwrap_or_default()
            .contains("disconnected (clean close code=1009 reason=message too big)")
    );
}
