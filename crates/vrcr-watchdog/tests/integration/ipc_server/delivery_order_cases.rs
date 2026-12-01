use std::io::Cursor;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use url::Url;
use vrcr_shared::first_party::FirstPartyPolicy;
use vrcr_watchdog::emitted::EmittedUrls;
use vrcr_watchdog::stats::Stats;

use super::*;

const GATEWAY_MEDIA: &str = "https://us1.vrcresolver.com/api/proxy/video.mp4?q=race-fixture";
const RELAY_PORT: u32 = 40_000;

struct ImpatientPlayer {
    request: Cursor<Vec<u8>>,
    stats: Arc<Stats>,
    gateway_path: String,
    reply: Vec<u8>,
    source_at_reply: Option<Option<String>>,
}

impl ImpatientPlayer {
    fn new(line: &str, stats: Arc<Stats>, gateway_path: String) -> ImpatientPlayer {
        ImpatientPlayer {
            request: Cursor::new(format!("{line}\n").into_bytes()),
            stats,
            gateway_path,
            reply: Vec::new(),
            source_at_reply: None,
        }
    }
}

impl AsyncRead for ImpatientPlayer {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().request).poll_read(context, buffer)
    }
}

impl AsyncWrite for ImpatientPlayer {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let player = self.get_mut();
        if player.source_at_reply.is_none() {
            player.source_at_reply =
                Some(player.stats.playback.source_for_path(&player.gateway_path));
        }
        player.reply.extend_from_slice(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn gateway_path(session: &str) -> String {
    let gateway = vrcr_shared::trust_gateway::build(
        &FirstPartyPolicy::default(),
        RELAY_PORT,
        GATEWAY_MEDIA,
        Some(session),
        "http",
    )
    .expect("the fixture media is a first-party proxy URL");
    Url::parse(&gateway)
        .expect("trust_gateway::build returns an absolute URL")
        .path()
        .to_owned()
}

#[tokio::test]
async fn a_player_retrying_on_the_reply_finds_its_gateway_session() {
    let stats = Arc::new(Stats::new(SystemTime::now()));
    let mesh = FakeMesh::always(Step::Reply {
        action: action::RESOLVED,
        reason: None,
        url: Some(GATEWAY_MEDIA),
        extra: None,
        retry_after_ms: None,
    });
    let ipc = Ipc::builder(mesh, Console::sink(), Log::disabled())
        .stats(Arc::clone(&stats))
        .emitted(Arc::new(EmittedUrls::default()))
        .build();
    let path = gateway_path("x1");
    let mut player = ImpatientPlayer::new(&request("avpro", ""), Arc::clone(&stats), path.clone());

    ipc.handle(&mut player).await;

    let reply: ResolveResponse =
        serde_json::from_slice(&player.reply).expect("one resolve response");
    assert_eq!(
        (reply.action.as_str(), reply.url.as_deref()),
        (action::RESOLVED, Some(GATEWAY_MEDIA))
    );
    assert_eq!(player.source_at_reply, Some(Some(URL.to_owned())));
    assert_eq!(stats.playback.source_for_path(&path), Some(URL.to_owned()));
}
