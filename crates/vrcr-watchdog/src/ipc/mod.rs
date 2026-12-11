pub mod framing;
#[cfg(windows)]
pub mod pipe;
pub mod server;
pub mod tcp;

use std::future::Future;
use tokio::time::Instant;

use vrcr_shared::wire::ResolveRequest;

pub use server::{Ipc, IpcBuilder};
pub use tcp::TcpIpcServer;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshResult {
    pub frame: Vec<u8>,
    pub action: String,
    pub reason: Option<String>,
    pub retry_after_ms: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feedback {
    pub url: String,
    pub kind: &'static str,
    pub ms_since_open: i32,
    pub delivered_height: Option<i32>,
    pub detail: Option<String>,
    pub correlation_id: Option<String>,
    pub source_url: Option<String>,
    pub signals: Option<crate::diagnostics::PlaybackSignals>,
}

pub trait Mesh: Send + Sync + 'static {
    fn current_node_host(&self) -> String;
    fn is_connected(&self) -> bool;
    fn resolve(
        &self,
        request: &ResolveRequest,
        deadline: Instant,
    ) -> impl Future<Output = Result<MeshResult, String>> + Send;
    fn send_playback_feedback(&self, feedback: Feedback);
}

pub fn caller_opted_into_v2(request: &ResolveRequest) -> bool {
    request.protocol_version.is_some()
        || request
            .correlation_id
            .as_deref()
            .is_some_and(|text| !text.is_empty())
        || request.accept_protocols.is_some()
        || request.accept_codecs.is_some()
        || request.max_audio_channels.is_some()
        || request.prefer_highest.is_some()
        || request
            .vrchat_format_arg
            .as_deref()
            .is_some_and(|field| !field.is_empty())
}
