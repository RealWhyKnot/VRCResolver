use super::*;
use crate::emitted::ServedDelivery;
use crate::resolve_cache::CacheCandidate;

#[derive(Default)]
pub(super) struct Delivery<'text> {
    pub(super) correlation: Option<&'text str>,
    pub(super) candidate: Option<CacheCandidate>,
    pub(super) cached: bool,
}

struct Recorded {
    caller_id: String,
    unity: Option<ServedDelivery>,
    warm_url: Option<String>,
}

fn correlation(request: &ResolveRequest, correlation_id: Option<&str>) -> String {
    correlation_id
        .filter(|id| !id.is_empty())
        .map_or_else(|| request.id.clone(), str::to_owned)
}

fn origin(request: &ResolveRequest, correlation_id: Option<&str>) -> Origin {
    Origin {
        source_url: request.url.clone(),
        correlation_id: Some(correlation(request, correlation_id)),
    }
}

impl<MeshClient: Mesh> Ipc<MeshClient> {
    pub(super) fn is_first_party_playback(&self, url: &str) -> bool {
        self.first_party
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_playback_proxy_url(url)
    }

    fn remember_ids(
        &self,
        request: &ResolveRequest,
        correlation_id: Option<&str>,
        caller_id: &str,
    ) {
        let Some(map) = self.emitted.as_deref() else {
            return;
        };
        let origin = origin(request, correlation_id);
        map.remember_id(&request.id, &origin);
        if caller_id != request.id {
            map.remember_id(caller_id, &origin);
        }
    }

    fn remember_frame(
        &self,
        request: &ResolveRequest,
        parsed: &ResolveResponse,
        correlation_id: Option<&str>,
    ) -> Option<(String, String)> {
        let url = parsed
            .url
            .as_deref()
            .filter(|url| !url.is_empty())
            .filter(|_| parsed.action == action::RESOLVED)?;
        if let Some(map) = self.emitted.as_deref() {
            map.remember_resolved(url, &origin(request, correlation_id), parsed.media_kind());
        }
        Some((url.to_owned(), parsed.id.clone()))
    }

    pub(super) async fn deliver_frame<Pipe: AsyncWrite + Unpin>(
        &self,
        pipe: &mut Pipe,
        request: &ResolveRequest,
        frame: &[u8],
        trace: &mut crate::diagnostics::resolve::ResolveTrace<'_>,
        delivery: Delivery<'_>,
    ) -> bool {
        let parsed = serde_json::from_slice::<ResolveResponse>(frame).ok();
        self.deliver_frame_parsed(pipe, request, frame, parsed.as_ref(), trace, delivery)
            .await
    }

    pub(super) async fn deliver_frame_parsed<Pipe: AsyncWrite + Unpin>(
        &self,
        pipe: &mut Pipe,
        request: &ResolveRequest,
        frame: &[u8],
        parsed: Option<&ResolveResponse>,
        trace: &mut crate::diagnostics::resolve::ResolveTrace<'_>,
        delivery: Delivery<'_>,
    ) -> bool {
        let (cached, correlation_id) = (delivery.cached, delivery.correlation);
        let summary = parsed.and_then(delivery_summary);
        let recorded =
            parsed.and_then(|parsed| self.record_before_reply(request, parsed, trace, delivery));
        if framing::write_frame(pipe, frame).await.is_err() {
            trace.reason = "wrapper_disconnected";
            trace.sent = "partial_or_none";
            return false;
        }
        if let Some(summary) = summary {
            self.log.line(&format!(
                "[ipc] resolved delivery id={}{} {summary}",
                request.id,
                correlation_id_suffix(correlation_id),
            ));
        }
        if let Some(parsed) = parsed {
            trace.reply_parsed(parsed, frame.len(), cached);
        } else {
            trace.reply(frame, cached);
        }
        if let Some(recorded) = recorded {
            if let Some(warm_url) = recorded.warm_url.as_deref() {
                (self.warm_playback)(warm_url);
            }
            self.remember_ids(request, correlation_id, &recorded.caller_id);
            if let (Some(served), Some(hint)) = (recorded.unity, self.hint.as_deref()) {
                hint.unity_served_for_request(served, Some(&recorded.caller_id));
            }
        }
        true
    }

    fn record_before_reply(
        &self,
        request: &ResolveRequest,
        parsed: &ResolveResponse,
        trace: &crate::diagnostics::resolve::ResolveTrace<'_>,
        delivery: Delivery<'_>,
    ) -> Option<Recorded> {
        let (url, caller_id) = self.remember_frame(request, parsed, delivery.correlation)?;
        let usable = vrcr_shared::url_guard::is_safe_to_emit(Some(&url))
            && (trace.request.player != Some(Player::AvPro)
                || vrcr_shared::url_guard::is_avpro_compatible_url(&url));
        let Some(player) = request.player.filter(|_| usable) else {
            return Some(Recorded {
                caller_id,
                unity: None,
                warm_url: None,
            });
        };
        let served = ServedDelivery {
            source_url: request.url.clone(),
            resolved_url: url,
            correlation_id: Some(correlation(request, delivery.correlation)),
            candidate: delivery.candidate,
            media_kind: parsed.media_kind(),
        };
        let mut warm_url = None;
        if self.is_first_party_playback(&served.resolved_url) {
            self.stats.playback.gateway_delivered(
                &trace.request.id,
                &caller_id,
                served.correlation_id.as_deref(),
            );
            if let Some(emitted) = &self.emitted {
                emitted.remember_delivery(&caller_id, player, served.clone());
            }
            if player == Player::AvPro && parsed.protocol.as_deref() == Some("hls") {
                warm_url = Some(served.resolved_url.clone());
            }
        }
        Some(Recorded {
            caller_id,
            unity: (player == Player::Unity).then_some(served),
            warm_url,
        })
    }

    pub(super) fn parse_mesh_response(
        &self,
        result: &MeshResult,
        node_host: &str,
        id: &str,
    ) -> Option<ResolveResponse> {
        match serde_json::from_slice::<ResolveResponse>(&result.frame) {
            Ok(response) => Some(response),
            Err(error) => {
                if result.action == action::RESOLVED
                    && !node_host.is_empty()
                    && self.cache.is_some()
                {
                    self.log
                        .line(&format!("[resolve-cache] store failed id={id}: {error}"));
                }
                None
            }
        }
    }

    pub(super) fn store_in_cache_parsed(
        &self,
        request: &ResolveRequest,
        node_host: &str,
        parsed: &ResolveResponse,
        id: &str,
        host: &str,
    ) -> Option<CacheCandidate> {
        let cache = self.cache.as_deref()?;
        if self
            .hint
            .as_deref()
            .is_some_and(|hint| hint.should_prefer_og(&request.url))
        {
            self.log.line(&format!(
                "[resolve-cache] store skipped id={id} host={host} reason=failure_hint_active"
            ));
            return None;
        }
        if parsed.live == Some(true) && parsed.validated == Some(false) {
            self.log.line(&format!(
                "[resolve-cache] store skipped id={id} host={host} reason=unvalidated_live"
            ));
            return None;
        }
        let default_ttl = parsed.expires_at.as_deref().unwrap_or_default().is_empty();
        let stored = cache.store_attributed(
            &Key::for_request(node_host, request),
            parsed,
            Some(
                request
                    .correlation_id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                    .unwrap_or(&request.id),
            ),
        );
        self.log.line(&format!(
            "[resolve-cache] stored id={id} host={host}{}",
            if default_ttl {
                " ttl=default"
            } else {
                " ttl=server"
            }
        ));
        stored.map(|(_, candidate)| candidate)
    }
}

pub(super) fn caller_frame(
    response: &mut ResolveResponse,
    raw_frame: &[u8],
    id: &str,
    public_message: &mut Option<String>,
) -> Option<Vec<u8>> {
    let message = response.public_message.take();
    let had_message =
        message.is_some() || memchr::memmem::find(raw_frame, b"\"public_message\"").is_some();
    if let Some(message) = message {
        *public_message = Some(message);
    }
    let changed_id = response.id != id;
    if changed_id {
        response.id = id.to_owned();
    }
    (had_message || changed_id)
        .then(|| serde_json::to_vec(response).ok())
        .flatten()
}

fn delivery_summary(parsed: &ResolveResponse) -> Option<String> {
    (parsed.live.is_some() || parsed.delivery.is_some() || parsed.validated.is_some()).then(|| {
        format!(
            "live={} delivery={} validated={}",
            flag(parsed.live),
            sanitize_for_console(parsed.delivery.as_deref().unwrap_or("-"), 32),
            flag(parsed.validated)
        )
    })
}

fn flag(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "-",
    }
}
