use crate::diagnostics::resolve::ResolveTrace;

use super::*;

impl<MeshClient: Mesh> Ipc<MeshClient> {
    pub(super) fn is_native_fallback_host(&self, url: &str) -> bool {
        self.native_fallback
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .matches_url(url)
    }

    pub(super) async fn answer_native_fallback<Pipe: AsyncWrite + Unpin>(
        &self,
        pipe: &mut Pipe,
        trace: &mut ResolveTrace<'_>,
        host: &str,
        correlation_id: Option<&str>,
    ) {
        let id = trace.request.id.clone();
        let frame = framing::fallback_frame(&id, fallback::NATIVE_FALLBACK_HOST);
        trace.reply(&frame, false);
        if framing::write_frame(pipe, &frame).await.is_err() {
            trace.finished = false;
            trace.reason = "wrapper_disconnected";
            trace.sent = "partial_or_none";
        }
        self.console
            .skipped(host, fallback::NATIVE_FALLBACK_HOST, None);
        self.console.log_write(
            Component::Ipc,
            &format!(
                "native fallback (site blocks the server) id={id}{} host={host}",
                correlation_id_suffix(correlation_id)
            ),
        );
    }
    pub(super) async fn answer_adult_disabled<Pipe: AsyncWrite + Unpin>(
        &self,
        pipe: &mut Pipe,
        trace: &mut ResolveTrace<'_>,
        host: &str,
        correlation_id: Option<&str>,
    ) {
        let id = trace.request.id.clone();
        let response = ResolveResponse {
            action: action::FALLBACK_NATIVE.to_owned(),
            id: id.clone(),
            reason: Some(fallback::ADULT_CONTENT_DISABLED.to_owned()),
            public_message: Some(vrcr_shared::console::ADULT_CONTENT_DISABLED_SENTENCE.to_owned()),
            ..ResolveResponse::default()
        };
        let frame = serde_json::to_vec(&response).unwrap_or_default();
        trace.reply(&frame, false);
        if framing::write_frame(pipe, &frame).await.is_err() {
            trace.finished = false;
            trace.reason = "wrapper_disconnected";
            trace.sent = "partial_or_none";
        }
        self.console
            .skipped(host, fallback::ADULT_CONTENT_DISABLED, None);
        self.console.log_write(
            Component::Ipc,
            &format!(
                "adult content blocked (18+ flag off) id={id}{} host={host}",
                correlation_id_suffix(correlation_id)
            ),
        );
    }
}

pub(super) fn is_native_fallback_reply(result: &MeshResult) -> bool {
    result.action == action::FALLBACK_NATIVE
        && result.reason.as_deref() == Some(fallback::NATIVE_FALLBACK_HOST)
}

pub(super) fn is_adult_disabled_reply(result: &MeshResult) -> bool {
    result.action == action::FALLBACK_NATIVE
        && result.reason.as_deref() == Some(fallback::ADULT_CONTENT_DISABLED)
}
