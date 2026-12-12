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
