use super::*;

impl Inner {
    pub(super) async fn wait_for_link(
        &self,
        reply: &mut oneshot::Receiver<MeshResult>,
    ) -> LinkWait {
        let mut woke = false;
        loop {
            let mut next = self.link_ready.subscribe();
            if let Some(link) = self.ready_link() {
                return LinkWait::Ready(link);
            }
            if !woke {
                self.wake_reconnect_loop();
                woke = true;
            }
            let mut settled = self.connect_settled.subscribe();
            let grace_end = *lock(&self.link_down_since) + self.config.reconnect_grace;
            let grace_ran_out = grace_end <= Self::now();
            if grace_ran_out && !self.connect_in_flight.load(Ordering::SeqCst) {
                return LinkWait::Gone;
            }
            tokio::select! {
                _ = next.changed() => {
                    woke = false;
                }
                result = &mut *reply => {
                    return match result {
                        Ok(mesh_result) => LinkWait::Reply(mesh_result),
                        Err(_) => LinkWait::Gone,
                    };
                }
                () = sleep_until(grace_end), if !grace_ran_out => {}
                _ = settled.changed(), if grace_ran_out => {
                    return match self.ready_link() {
                        Some(link) => LinkWait::Ready(link),
                        None => LinkWait::Gone,
                    };
                }
            }
        }
    }

    pub(super) async fn wait_for_reply(
        self: &Arc<Self>,
        link: &Arc<Link>,
        reply: &mut oneshot::Receiver<MeshResult>,
    ) -> ReplyWait {
        loop {
            let window_start = Self::now();
            tokio::select! {
                result = &mut *reply => {
                    return match result {
                        Ok(mesh_result) => ReplyWait::Got(mesh_result),
                        Err(_) => ReplyWait::Dropped,
                    };
                }
                () = link.wait_down() => return ReplyWait::Dropped,
                () = sleep(self.config.stall_probe_after) => self.probe_if_quiet(link, window_start),
            }
        }
    }

    pub(super) async fn resolve(
        self: Arc<Self>,
        mut request: ResolveRequest,
        deadline: Instant,
    ) -> MeshResult {
        if request.id.is_empty() {
            request.id = identity::fresh_id();
        }
        let id = request.id.clone();
        if lock(&self.rate_limited_until).is_some_and(|until| until > Self::now()) {
            return frames::fallback_result(&id, fallback::RATE_LIMITED);
        }
        let (sender, mut receiver) = oneshot::channel();
        lock(&self.pending).insert(id.clone(), sender);
        let correlation_id = request
            .correlation_id
            .clone()
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| id.clone());
        lock(&self.inflight_correlation_ids).insert(id.clone(), correlation_id);
        let _guard = PendingGuard {
            inner: &self,
            id: id.clone(),
        };
        match timeout_at(
            deadline,
            self.resolve_loop(&mut request, &mut receiver, deadline),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => frames::fallback_result(&id, fallback::CLIENT_DEADLINE_EXCEEDED),
        }
    }

    pub(super) async fn resolve_loop(
        self: &Arc<Self>,
        request: &mut ResolveRequest,
        receiver: &mut oneshot::Receiver<MeshResult>,
        deadline: Instant,
    ) -> MeshResult {
        let id = request.id.clone();
        let correlation_id = correlation_id_suffix(request.correlation_id.as_deref());
        let mut sends = 0u32;
        let mut drops = 0u32;
        loop {
            let link = match self.wait_for_link(receiver).await {
                LinkWait::Reply(mesh_result) => return mesh_result,
                LinkWait::Gone => {
                    self.forget_pending(&id);
                    if sends > 0 {
                        self.log.line(&format!(
                            "[mesh] no reconnect within {}s; failing id={id}{correlation_id}",
                            secs(self.config.reconnect_grace)
                        ));
                    }
                    return frames::fallback_result(&id, fallback::SERVER_UNREACHABLE);
                }
                LinkWait::Ready(link) => link,
            };
            if let Ok(mesh_result) = receiver.try_recv() {
                return mesh_result;
            }
            let (protocol_version, is_v4_native) = {
                let server = lock(&self.server);
                (server.protocol_version, server.is_v4_native)
            };
            if protocol_version >= 2
                && request.protocol_version.is_none()
                && caller_opted_into_v2(request)
            {
                request.protocol_version = Some(wire::CLIENT_PROTOCOL_VERSION);
            }
            request.wrapper_deadline_ms = Some(frames::wire_deadline_for(deadline, Self::now()));
            let send_outcome = if is_v4_native {
                match frames::encode_msgpack_control(&*request) {
                    Ok(bytes) => self.send_binary(&link, bytes).await,
                    Err(error) => {
                        self.forget_pending(&id);
                        self.console.log_warn(
                            Component::Mesh,
                            &format!("request serialization failed id={id}: {error}"),
                        );
                        return frames::fallback_result(&id, fallback::INTERNAL_ERROR);
                    }
                }
            } else {
                match serde_json::to_string(&*request) {
                    Ok(part) => self.send_text(&link, part).await,
                    Err(error) => {
                        self.forget_pending(&id);
                        self.console.log_warn(
                            Component::Mesh,
                            &format!("request serialization failed id={id}: {error}"),
                        );
                        return frames::fallback_result(&id, fallback::INTERNAL_ERROR);
                    }
                }
            };
            let sent = match send_outcome {
                Ok(flag) => flag,
                Err(text) => {
                    self.console.log_warn(
                        Component::Mesh,
                        &format!(
                            "send failed id={id}{correlation_id}: {}",
                            crate::diagnostics::error_kind(&text)
                        ),
                    );
                    false
                }
            };
            if !sent {
                let link_dropped = tokio::select! {
                    () = link.wait_down() => true,
                    result = &mut *receiver => {
                        return result.unwrap_or_else(|_| frames::fallback_result(&id, fallback::SERVER_UNREACHABLE));
                    }
                    () = sleep(self.config.reconnect_grace) => {
                        self.forget_pending(&id);
                        return frames::fallback_result(&id, fallback::SERVER_UNREACHABLE);
                    }
                };
                if link_dropped && sends > 0 {
                    drops += 1;
                    if drops > 1 {
                        return self.give_up_after_resend(&id, &correlation_id);
                    }
                }
                continue;
            }
            sends += 1;
            if sends > 1 {
                self.log.line(&format!(
                    "[mesh] resent id={id}{correlation_id} after reconnect (send {sends})"
                ));
            }
            match self.wait_for_reply(&link, receiver).await {
                ReplyWait::Got(mesh_result) => return mesh_result,
                ReplyWait::Dropped => {
                    if let Ok(mesh_result) = receiver.try_recv() {
                        return mesh_result;
                    }
                }
            }
            drops += 1;
            if drops > 1 {
                return self.give_up_after_resend(&id, &correlation_id);
            }
            self.log.line(&format!(
                "[mesh] connection dropped with id={id}{correlation_id} pending; resending after reconnect"
            ));
        }
    }

    pub(super) fn give_up_after_resend(&self, id: &str, correlation_id: &str) -> MeshResult {
        self.forget_pending(id);
        self.log.line(&format!(
            "[mesh] connection dropped again with id={id}{correlation_id} pending; not resending a second time"
        ));
        frames::fallback_result(id, fallback::SERVER_UNREACHABLE)
    }

    pub(super) fn fail_all_pending(&self, reason: &str) {
        lock(&self.inflight_correlation_ids).clear();
        let mut drained: Vec<(String, oneshot::Sender<MeshResult>)> =
            lock(&self.pending).drain().collect();
        if drained.is_empty() {
            return;
        }
        drained.sort_by(|first, right| first.0.cmp(&right.0));
        let ids: Vec<&str> = drained.iter().map(|(id, _)| id.as_str()).collect();
        let list = if ids.len() <= MAX_IDS_IN_LINE {
            ids.join(",")
        } else {
            format!(
                "{},...(+{})",
                ids[..MAX_IDS_IN_LINE].join(","),
                ids.len() - MAX_IDS_IN_LINE
            )
        };
        self.console.log_warn(
            Component::Mesh,
            &format!(
                "failing {} pending requests reason={reason} ids={list}",
                drained.len()
            ),
        );
        for (id, sender) in drained {
            let _ = sender.send(frames::fallback_result(&id, reason));
        }
    }

    pub(super) fn complete(&self, id: &str, result: MeshResult) -> bool {
        let Some(sender) = lock(&self.pending).remove(id) else {
            return false;
        };
        let _ = sender.send(result);
        true
    }

    pub(super) fn lookup_recent_correlation_id(&self, url: &str) -> Option<String> {
        let mut recent = lock(&self.recent_correlation_ids);
        let (correlation_id, at) = recent.get(url)?.clone();
        if at.elapsed() > RECENT_CORRELATION_IDS_TTL {
            recent.remove(url);
            return None;
        }
        drop(recent);
        Some(correlation_id)
    }

    pub(super) fn remember_resolved_url_correlation_id(&self, url: &str, correlation_id: &str) {
        if url.is_empty() || correlation_id.is_empty() {
            return;
        }
        let mut recent = lock(&self.recent_correlation_ids);
        recent.insert(url.to_owned(), (correlation_id.to_owned(), Self::now()));
        if recent.len() <= MAX_RECENT_CORRELATION_IDS {
            return;
        }
        let oldest = recent
            .iter()
            .min_by_key(|(_, (_, at))| *at)
            .map(|(key, _)| key.clone());
        if let Some(key) = oldest {
            recent.remove(&key);
        }
    }
}
