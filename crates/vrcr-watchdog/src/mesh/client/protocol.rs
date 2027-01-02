use super::*;

impl Inner {
    pub(super) fn parse_failure_count(&self, key: &str) -> Option<u32> {
        let now = Self::now();
        let mut map = lock(&self.parse_failures);
        let count = match map.get_mut(key) {
            Some((last, count)) => {
                if now.duration_since(*last) >= PARSE_FAILURE_WINDOW {
                    let reported = count.saturating_add(1);
                    *last = now;
                    *count = 0;
                    Some(reported)
                } else {
                    *count = count.saturating_add(1);
                    None
                }
            }
            None => {
                map.insert(key.to_owned(), (now, 0));
                Some(1)
            }
        };
        drop(map);
        count
    }

    pub(super) async fn send_pong(&self, link: Option<&Arc<Link>>) {
        if let Some(link) = link.filter(|link| link.is_open()) {
            let is_v5 = lock(&self.server).is_v5;
            if is_v5
                && let Ok(bytes) = frames::encode_msgpack_control(
                    &serde_json::json!({"action": wire::action::PONG}),
                )
            {
                let _ = self.send_binary(link, bytes).await;
                return;
            }
            let _ = self.send_text(link, frames::PONG_FRAME.to_owned()).await;
        }
    }

    pub(super) fn abort_link(link: Option<&Arc<Link>>) {
        if let Some(link) = link {
            link.abort();
        }
    }

    pub(super) fn settle_welcome(link: Option<&Arc<Link>>) {
        if let Some(link) = link {
            link.settle_welcome();
        }
    }

    pub(super) fn apply_first_party(
        &self,
        features: Option<&[String]>,
        hosts: Option<&[String]>,
        paths: Option<&[String]>,
    ) {
        if has_feature(features, feature::WELCOME_HOSTS) {
            let policy = FirstPartyPolicy::with_server_provided(hosts, paths);
            *self
                .first_party
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = policy;
        }
    }

    pub(super) fn apply_native_fallback(&self, hosts: Option<&[String]>) {
        let list = NativeFallbackHosts::new(hosts.unwrap_or_default());
        *self
            .native_fallback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = list;
    }

    pub(super) fn finish_resolve(
        &self,
        id: &str,
        resolved_url: Option<&str>,
        resolved: bool,
        result: MeshResult,
    ) -> bool {
        if id.is_empty() {
            return false;
        }
        let correlation_id = lock(&self.inflight_correlation_ids).remove(id);
        if resolved
            && let (Some(correlation_id), Some(url)) = (correlation_id.as_deref(), resolved_url)
        {
            self.remember_resolved_url_correlation_id(url, correlation_id);
        }
        let mut sink = lock(&self.pending);
        let Some(sender) = sink.remove(id) else {
            return false;
        };
        drop(sink);
        if resolved {
            self.reconnect_attempt.store(0, Ordering::SeqCst);
        }
        let _ = sender.send(result);
        true
    }

    pub(super) fn notify_revocation(&self, revocation: &Revocation) {
        if revocation.reason.as_deref() != Some(fallback::PLAYBACK_FAILED) {
            self.log.line(&format!(
                "[mesh] late fallback_native ignored id={} reason={}",
                sanitize_for_console(&revocation.request_id, 32),
                sanitize_for_console(revocation.reason.as_deref().unwrap_or("?"), 32)
            ));
            return;
        }
        let sink = self
            .revoked
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        self.log.line(&format!(
            "[mesh] unsolicited fallback_native id={}{} reason={}",
            sanitize_for_console(&revocation.request_id, 32),
            revocation
                .correlation_id
                .as_deref()
                .map(|text| format!(" cid={}", sanitize_for_console(text, 32)))
                .unwrap_or_default(),
            sanitize_for_console(revocation.reason.as_deref().unwrap_or("?"), 32)
        ));
        if let Some(sink) = sink {
            sink(revocation);
        }
    }

    pub(super) async fn dispatch_text(self: &Arc<Self>, link: Option<&Arc<Link>>, payload: &[u8]) {
        let root: Value = match serde_json::from_slice(payload) {
            Ok(value) => value,
            Err(error) => {
                if let Some(count) = self.parse_failure_count("json") {
                    self.console.log_warn(
                        Component::Mesh,
                        &format!(
                            "frame parse failed (json x{count} in last min): {:?} line={} column={} bytes={}",
                            error.classify(),
                            error.line(),
                            error.column(),
                            payload.len()
                        ),
                    );
                }
                return;
            }
        };
        let name = frames::string_field(&root, "action")
            .unwrap_or_default()
            .to_owned();
        match name.as_str() {
            action::RESOLVED | action::FALLBACK_NATIVE => {
                let resolved = name == action::RESOLVED;
                let id = frames::string_field(&root, "id").unwrap_or_default();
                let reason = frames::string_field(&root, "reason").map(str::to_owned);
                let retry_after_ms = if resolved {
                    None
                } else {
                    frames::i32_field(&root, "retry_after_ms")
                };
                let url = if resolved {
                    frames::string_field(&root, "url")
                } else {
                    None
                };
                let revocation = (!resolved).then(|| Revocation {
                    request_id: id.to_owned(),
                    correlation_id: frames::string_field(&root, frames::CORRELATION_ID)
                        .filter(|text| !text.is_empty())
                        .map(str::to_owned),
                    url: frames::string_field(&root, "source_url")
                        .or_else(|| frames::string_field(&root, "url"))
                        .filter(|url| !url.is_empty())
                        .map(str::to_owned),
                    reason: reason.clone(),
                });
                if resolved && let Some(bytes) = root.get("bytes_estimate").and_then(Value::as_i64)
                {
                    self.stats.record_bytes_estimate(bytes);
                }
                if !resolved {
                    self.log
                        .line(&frames::fallback_native_line(id, reason.as_deref()));
                }
                let result = MeshResult {
                    frame: payload.to_vec(),
                    action: name.clone(),
                    reason,
                    retry_after_ms,
                };
                if !self.finish_resolve(id, url.filter(|url| !url.is_empty()), resolved, result)
                    && let Some(revocation) = revocation
                {
                    self.notify_revocation(&revocation);
                }
            }
            action::WELCOME => self.on_welcome(link, payload),
            action::WELCOME_CACHED => self.on_welcome_cached(link, payload),
            action::RESOLVE_LOG => self.log.line(&frames::resolve_log_line(&root)),
            action::PLAYBACK_QUALITY_UPDATE => self.log.line(&frames::playback_quality_line(&root)),
            action::RATE_LIMITED => self.on_rate_limited(&root),
            action::PROTOCOL_ERROR => self.on_protocol_error(&root),
            action::PONG => *lock(&self.last_pong) = Some(Self::now()),
            action::PING => self.send_pong(link).await,
            other => self.console.log_warn(
                Component::Mesh,
                &format!(
                    "unknown action -- discarding: {}",
                    sanitize_for_console(other, 64)
                ),
            ),
        }
    }

    pub(super) fn on_welcome(&self, link: Option<&Arc<Link>>, payload: &[u8]) {
        let welcome: WelcomeFrame = match serde_json::from_slice(payload) {
            Ok(welcome_frame) => welcome_frame,
            Err(error) => {
                self.console.log_warn(
                    Component::Mesh,
                    &format!(
                        "welcome parse failed -- assuming v1 server: {:?} line={} column={} bytes={}",
                        error.classify(),
                        error.line(),
                        error.column(),
                        payload.len()
                    ),
                );
                {
                    let mut guard = lock(&self.server);
                    if guard.protocol_version == 0 {
                        guard.protocol_version = 1;
                    }
                }
                self.apply_native_fallback(None);
                Self::settle_welcome(link);
                return;
            }
        };
        let (is_v4_native, is_v5) = {
            let guard = lock(&self.server);
            (guard.is_v4_native, guard.is_v5)
        };
        let max_version = if is_v5 {
            wire::CLIENT_PROTOCOL_VERSION_V5
        } else {
            wire::CLIENT_PROTOCOL_VERSION
        };
        let negotiated = welcome.protocol_version.clamp(1, max_version);
        let default_format = if is_v4_native {
            format::MSGPACK
        } else {
            format::JSON
        };
        let negotiated_format = welcome
            .negotiated_format
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default_format.to_owned());
        let is_msgpack = negotiated_format == format::MSGPACK;
        let (is_v3, host) = {
            let mut guard = lock(&self.server);
            guard.protocol_version = negotiated;
            guard.node = welcome.node.clone();
            guard.features = welcome.features.clone();
            guard.warp_active = welcome.warp_active;
            guard.server_version = welcome.server_version.clone();
            guard.yt_dlp_version = welcome.yt_dlp_version.clone();
            guard.negotiated_format = negotiated_format.clone();
            guard.is_msgpack = is_msgpack;
            (guard.is_v3, guard.current_host.clone())
        };
        self.log.line(&format!(
            "[mesh][v3.1] negotiated_format={negotiated_format} isMsgpack={is_msgpack}"
        ));
        if welcome.features.is_none() {
            self.console
                .log_warn(Component::Mesh, "welcome missing required field: features");
        }
        self.apply_first_party(
            welcome.features.as_deref(),
            welcome.first_party_hosts.as_deref(),
            welcome.playback_proxy_paths.as_deref(),
        );
        self.apply_native_fallback(welcome.native_fallback_hosts.as_deref());
        let features = match welcome.features.as_deref() {
            Some(fields) if !fields.is_empty() => format!("[{}]", fields.join(",")),
            _ => "[]".to_owned(),
        };
        self.console.log_write(
            Component::Mesh,
            &format!(
                "welcome node={} v={} (negotiated={negotiated}) server={} yt-dlp={} warp_active={} features={}",
                welcome.node.as_deref().unwrap_or("?"),
                welcome.protocol_version,
                welcome.server_version.as_deref().unwrap_or("?"),
                welcome.yt_dlp_version.as_deref().unwrap_or("?"),
                welcome.warp_active.map_or_else(|| "?".to_owned(), |flag| flag.to_string()),
                sanitize_for_console(&features, 240)
            ),
        );
        if is_v3
            && !host.is_empty()
            && let Some(hash) = welcome
                .welcome_hash
                .as_deref()
                .filter(|host| !host.is_empty())
        {
            self.welcome_cache.store(&host, &welcome, hash);
        }
        Self::settle_welcome(link);
    }

    pub(super) fn on_welcome_cached(&self, link: Option<&Arc<Link>>, payload: &[u8]) {
        let (is_v3, is_v4_native, is_v5, host) = {
            let guard = lock(&self.server);
            (
                guard.is_v3,
                guard.is_v4_native,
                guard.is_v5,
                guard.current_host.clone(),
            )
        };
        if !is_v3 {
            self.console.log_warn(
                Component::Mesh,
                "welcome_cached received on non-v3 connection -- protocol error, reconnecting",
            );
            Self::abort_link(link);
            return;
        }
        let cached: WelcomeCachedFrame = match serde_json::from_slice(payload) {
            Ok(cached_frame) => cached_frame,
            Err(error) => {
                self.console.log_warn(
                    Component::Mesh,
                    &format!(
                        "welcome_cached parse failed: {:?} line={} column={} bytes={}",
                        error.classify(),
                        error.line(),
                        error.column(),
                        payload.len()
                    ),
                );
                {
                    let mut guard = lock(&self.server);
                    if guard.protocol_version == 0 {
                        guard.protocol_version = 1;
                    }
                }
                Self::settle_welcome(link);
                return;
            }
        };
        let Some(entry) = self.welcome_cache.get(&host) else {
            self.welcome_cache.invalidate(&host);
            self.console.log_warn(
                Component::Mesh,
                "welcome_cached but local entry missing -- invalidating + reconnecting",
            );
            Self::abort_link(link);
            return;
        };
        let max_version = if is_v5 {
            wire::CLIENT_PROTOCOL_VERSION_V5
        } else {
            wire::CLIENT_PROTOCOL_VERSION
        };
        let negotiated = cached.protocol_version.clamp(1, max_version);
        let default_format = if is_v4_native {
            format::MSGPACK
        } else {
            format::JSON
        };
        let negotiated_format = cached
            .negotiated_format
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default_format.to_owned());
        let node = cached.node.clone().or_else(|| entry.node.clone());
        {
            let mut guard = lock(&self.server);
            guard.protocol_version = negotiated;
            guard.node = node.clone();
            guard.features = entry.features.clone();
            guard.warp_active = cached.warp_active.or(entry.warp_active);
            guard.server_version = entry.server_version.clone();
            guard.yt_dlp_version = entry.yt_dlp_version.clone();
            guard.is_msgpack = negotiated_format == format::MSGPACK;
            guard.negotiated_format = negotiated_format.clone();
        }
        self.apply_first_party(
            entry.features.as_deref(),
            entry.first_party_hosts.as_deref(),
            entry.playback_proxy_paths.as_deref(),
        );
        self.apply_native_fallback(entry.native_fallback_hosts.as_deref());
        self.log.line(&format!(
            "[mesh][v3] welcome_cached hit node={} v={negotiated} negotiated_format={negotiated_format} features={}",
            node.as_deref().unwrap_or("?"),
            entry
                .features
                .as_deref()
                .map_or_else(|| "<none>".to_owned(), |fields| fields.join(","))
        ));
        Self::settle_welcome(link);
    }

    pub(super) fn on_rate_limited(&self, root: &Value) {
        let mesh_action = frames::string_field(root, wire::field::MESH_ACTION).unwrap_or_default();
        let limited_id = frames::string_field(root, "id").filter(|text| !text.is_empty());
        let retry_after = frames::i32_field(root, wire::field::RETRY_AFTER_SECONDS).unwrap_or(0);
        let cooldown = retry_after.clamp(1, MAX_RATE_LIMIT_COOLDOWN_SECONDS);
        self.console.log_warn(
            Component::Mesh,
            &format!(
                "server rate-limited {} -- pausing for {cooldown}s",
                sanitize_for_console(mesh_action, 32)
            ),
        );
        self.console.notice(
            vrcr_shared::console::Color::Yellow,
            &format!("The server asked VRCResolver to slow down. Waiting {cooldown}s."),
        );
        if mesh_action != action::RESOLVE {
            return;
        }
        let secs = u64::try_from(cooldown).unwrap_or(1);
        *lock(&self.rate_limited_until) = Some(Self::now() + Duration::from_secs(secs));
        match limited_id {
            Some(id) => {
                lock(&self.inflight_correlation_ids).remove(id);
                self.complete(id, frames::fallback_result(id, fallback::RATE_LIMITED));
            }
            None => self.fail_all_pending(fallback::RATE_LIMITED),
        }
    }

    pub(super) fn on_protocol_error(&self, root: &Value) {
        let reason = frames::string_field(root, "reason").unwrap_or_default();
        let field = frames::string_field(root, "field").unwrap_or_default();
        let id = frames::string_field(root, "id");
        let mut line = format!(
            "server protocol_error reason={}",
            sanitize_for_console(reason, 48)
        );
        if !field.is_empty() {
            let _ = write!(line, " field={}", sanitize_for_console(field, 48));
        }
        if let Some(id) = id {
            let _ = write!(line, " id={}", sanitize_for_console(id, 32));
        }
        self.console.log_warn(Component::Mesh, &line);
        self.console
            .event(vrcr_shared::console::Notice::ProtocolError);
        if let Some(id) = id.filter(|text| !text.is_empty()) {
            lock(&self.inflight_correlation_ids).remove(id);
            self.complete(id, frames::fallback_result(id, fallback::PROTOCOL_ERROR));
        }
    }

    pub(super) async fn dispatch_binary(
        self: &Arc<Self>,
        link: Option<&Arc<Link>>,
        payload: &[u8],
    ) {
        let frame = match frames::decode_binary(payload) {
            Ok(binary_frame) => binary_frame,
            Err(detail) => {
                let key = format!("binary:{}", detail.split(':').next().unwrap_or_default());
                if let Some(count) = self.parse_failure_count(&key) {
                    self.console.log_warn(
                        Component::Mesh,
                        &format!(
                            "binary frame parse failed ({key} x{count} in last min): {} bytes={}",
                            sanitize_for_console(&detail, 200),
                            payload.len()
                        ),
                    );
                }
                return;
            }
        };
        match frame {
            BinaryFrame::Resolved(response) => {
                if response.id.is_empty() {
                    return;
                }
                if let Some(bytes) = response.bytes_estimate {
                    self.stats.record_bytes_estimate(bytes);
                }
                let result = MeshResult {
                    frame: json_frame(&response),
                    action: action::RESOLVED.to_owned(),
                    reason: None,
                    retry_after_ms: None,
                };
                let url = response.url.as_deref().filter(|url| !url.is_empty());
                self.finish_resolve(&response.id, url, true, result);
            }
            BinaryFrame::FallbackNative(response) => {
                if response.id.is_empty() {
                    return;
                }
                self.log.line(&frames::fallback_native_line(
                    &response.id,
                    response.reason.as_deref(),
                ));
                let result = MeshResult {
                    frame: json_frame(&response),
                    action: action::FALLBACK_NATIVE.to_owned(),
                    reason: response.reason.clone(),
                    retry_after_ms: response.retry_after_ms,
                };
                if !self.finish_resolve(&response.id, None, false, result) {
                    self.notify_revocation(&Revocation {
                        request_id: response.id.clone(),
                        correlation_id: response
                            .extra
                            .get(frames::CORRELATION_ID)
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                            .map(str::to_owned),
                        url: response.url.filter(|url| !url.is_empty()),
                        reason: response.reason,
                    });
                }
            }
            BinaryFrame::ResolveLog { id, message } => self.log.line(&format!(
                "[mesh][resolve_log] id={} {}",
                sanitize_for_console(&id, 32),
                sanitize_for_console(&message, 240)
            )),
            BinaryFrame::Pong => {
                *lock(&self.last_pong) = Some(Self::now());
                if !lock(&self.server).is_v5 {
                    self.log.line(
                        "[mesh] pong received via binary path (server should send as Text per v3.1 spec)",
                    );
                }
            }
            BinaryFrame::Ping => {
                self.log
                    .line("[mesh] ping received via binary path (server should send as Text per v3.1 spec)");
                self.send_pong(link).await;
            }
            BinaryFrame::Other(name)
                if name == action::PROTOCOL_ERROR || name == action::RATE_LIMITED =>
            {
                self.console.log_warn(
                    Component::Mesh,
                    &format!(
                        "{name} received via binary path (server should send as Text per v3.1 spec)"
                    ),
                );
            }
            BinaryFrame::Other(name) => self.console.log_warn(
                Component::Mesh,
                &format!(
                    "unknown binary action -- discarding: {}",
                    sanitize_for_console(&name, 64)
                ),
            ),
        }
    }
}
