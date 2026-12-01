use super::*;
use crate::emitted::ServedDelivery;
use crate::resolve_cache::CacheCandidate;

#[derive(Default)]
pub(super) struct Delivery<'a> {
    pub(super) correlation: Option<&'a str>,
    pub(super) candidate: Option<CacheCandidate>,
    pub(super) cached: bool,
}

struct Recorded {
    caller_id: String,
    unity: Option<ServedDelivery>,
}

fn correlation(req: &ResolveRequest, cid: Option<&str>) -> String {
    cid.filter(|id| !id.is_empty())
        .map_or_else(|| req.id.clone(), str::to_owned)
}

fn origin(req: &ResolveRequest, cid: Option<&str>) -> Origin {
    Origin {
        source_url: req.url.clone(),
        correlation_id: Some(correlation(req, cid)),
    }
}

impl<M: Mesh> Ipc<M> {
    pub(super) fn is_first_party_playback(&self, url: &str) -> bool {
        self.first_party
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_playback_proxy_url(url)
    }

    fn remember_ids(&self, req: &ResolveRequest, cid: Option<&str>, caller_id: &str) {
        let Some(map) = self.emitted.as_deref() else {
            return;
        };
        let origin = origin(req, cid);
        map.remember_id(&req.id, &origin);
        if caller_id != req.id {
            map.remember_id(caller_id, &origin);
        }
    }

    fn remember_frame(
        &self,
        req: &ResolveRequest,
        frame: &[u8],
        cid: Option<&str>,
    ) -> Option<(String, String)> {
        let Ok(parsed) = serde_json::from_slice::<ResolveResponse>(frame) else {
            return None;
        };
        if parsed.live.is_some() || parsed.delivery.is_some() || parsed.validated.is_some() {
            self.log.line(&format!(
                "[ipc] resolved delivery id={}{} live={} delivery={} validated={}",
                req.id,
                cid_suffix(cid),
                flag(parsed.live),
                sanitize_for_console(parsed.delivery.as_deref().unwrap_or("-"), 32),
                flag(parsed.validated)
            ));
        }
        let url = parsed
            .url
            .filter(|url| !url.is_empty())
            .filter(|_| parsed.action == action::RESOLVED)?;
        if let Some(map) = self.emitted.as_deref() {
            map.remember(&url, &origin(req, cid));
        }
        Some((url, parsed.id))
    }

    pub(super) async fn deliver_frame<S: AsyncWrite + Unpin>(
        &self,
        pipe: &mut S,
        req: &ResolveRequest,
        frame: &[u8],
        trace: &mut crate::diagnostics::resolve::ResolveTrace<'_>,
        delivery: Delivery<'_>,
    ) -> bool {
        let (cached, cid) = (delivery.cached, delivery.correlation);
        let recorded = self.record_before_reply(req, frame, trace, delivery);
        if framing::write_frame(pipe, frame).await.is_err() {
            trace.reason = "wrapper_disconnected";
            trace.sent = "partial_or_none";
            return false;
        }
        trace.reply(frame, cached);
        if let Some(recorded) = recorded {
            self.remember_ids(req, cid, &recorded.caller_id);
            if let (Some(served), Some(hint)) = (recorded.unity, self.hint.as_deref()) {
                hint.unity_served_for_request(served, Some(&recorded.caller_id));
            }
        }
        true
    }

    fn record_before_reply(
        &self,
        req: &ResolveRequest,
        frame: &[u8],
        trace: &crate::diagnostics::resolve::ResolveTrace<'_>,
        delivery: Delivery<'_>,
    ) -> Option<Recorded> {
        let (url, caller_id) = self.remember_frame(req, frame, delivery.correlation)?;
        let usable = vrcr_shared::url_guard::is_safe_to_emit(Some(&url))
            && (trace.request.player != Some(Player::AvPro)
                || vrcr_shared::url_guard::is_avpro_compatible_url(&url));
        let Some(player) = req.player.filter(|_| usable) else {
            return Some(Recorded {
                caller_id,
                unity: None,
            });
        };
        let served = ServedDelivery {
            source_url: req.url.clone(),
            resolved_url: url,
            correlation_id: Some(correlation(req, delivery.correlation)),
            candidate: delivery.candidate,
        };
        if self.is_first_party_playback(&served.resolved_url) {
            self.stats.playback.gateway_delivered(
                &trace.request.id,
                &caller_id,
                served.correlation_id.as_deref(),
            );
            if let Some(emitted) = &self.emitted {
                emitted.remember_delivery(&caller_id, player, served.clone());
            }
        }
        Some(Recorded {
            caller_id,
            unity: (player == Player::Unity).then_some(served),
        })
    }

    pub(super) fn store_in_cache(
        &self,
        req: &ResolveRequest,
        node_host: &str,
        frame: &[u8],
        id: &str,
        host: &str,
    ) -> Option<CacheCandidate> {
        let cache = self.cache.as_deref()?;
        if self
            .hint
            .as_deref()
            .is_some_and(|hint| hint.should_prefer_og(&req.url))
        {
            self.log.line(&format!(
                "[resolve-cache] store skipped id={id} host={host} reason=failure_hint_active"
            ));
            return None;
        }
        match serde_json::from_slice::<ResolveResponse>(frame) {
            Ok(parsed) if parsed.live == Some(true) && parsed.validated == Some(false) => {
                self.log.line(&format!(
                    "[resolve-cache] store skipped id={id} host={host} reason=unvalidated_live"
                ));
                None
            }
            Ok(parsed) => {
                let default_ttl = parsed.expires_at.as_deref().unwrap_or_default().is_empty();
                let stored = cache.store_attributed(
                    &Key::for_request(node_host, req),
                    &parsed,
                    Some(
                        req.correlation_id
                            .as_deref()
                            .filter(|id| !id.is_empty())
                            .unwrap_or(&req.id),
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
            Err(error) => {
                self.log
                    .line(&format!("[resolve-cache] store failed id={id}: {error}"));
                None
            }
        }
    }
}

pub(super) fn caller_frame(
    response: &mut serde_json::Value,
    id: &str,
    public_message: &mut Option<String>,
) -> Option<Vec<u8>> {
    let fields = response.as_object_mut()?;
    let message = fields.remove("public_message");
    let had_message = message.is_some();
    if let Some(serde_json::Value::String(message)) = message {
        *public_message = Some(message);
    }
    let changed_id = fields.get("id").and_then(serde_json::Value::as_str) != Some(id);
    if changed_id {
        fields.insert("id".to_owned(), serde_json::Value::String(id.to_owned()));
    }
    (had_message || changed_id)
        .then(|| serde_json::to_vec(response).ok())
        .flatten()
}

fn flag(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "-",
    }
}
