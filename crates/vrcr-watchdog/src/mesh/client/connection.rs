use super::*;

impl Inner {
    pub(super) async fn run(self: Arc<Self>) {
        let mut shutdown = self.shutdown.subscribe();
        loop {
            if *shutdown.borrow() {
                break;
            }
            *lock(&self.last_attempt_start) = Self::now();
            let link = match self.attempt(&mut shutdown).await {
                Attempt::Cancelled => break,
                Attempt::Ended(link) => link,
            };
            if *shutdown.borrow() {
                break;
            }
            if self.quiet_handoff.load(Ordering::SeqCst) {
                self.reconnect_attempt.store(0, Ordering::SeqCst);
                self.stats.record_reconnect();
                if !self
                    .wait_before_reconnect(HANDOFF_RECONNECT_MS, &mut shutdown)
                    .await
                {
                    break;
                }
                continue;
            }
            let stayed_up = link
                .as_ref()
                .is_some_and(|link| link.was_ready.load(Ordering::SeqCst))
                && lock(&self.link_ready_at)
                    .is_some_and(|instant| instant.elapsed() >= self.config.stable_link_after);
            if stayed_up {
                self.reconnect_attempt.store(0, Ordering::SeqCst);
                self.consecutive_handoffs.store(0, Ordering::SeqCst);
            }
            let attempt = self.reconnect_attempt.fetch_add(1, Ordering::SeqCst) + 1;
            self.stats.record_reconnect();
            let wait_ms = (self.config.next_backoff_ms)(attempt);
            if attempt <= 5 || attempt.is_multiple_of(10) {
                self.console.log_write(
                    Component::Mesh,
                    &format!("reconnect attempt {attempt} in {} s", wait_ms / 1000),
                );
            }
            if !self.wait_before_reconnect(wait_ms, &mut shutdown).await {
                break;
            }
        }
    }

    pub(super) async fn wait_before_reconnect(
        &self,
        wait_ms: u64,
        shutdown: &mut watch::Receiver<bool>,
    ) -> bool {
        let wait = Duration::from_millis(wait_ms);
        let backoff_end = Self::now() + wait;
        let mut wake = self.wake.subscribe();
        let woke = tokio::select! {
            () = sleep(wait) => false,
            _ = wake.wait_for(|flag| *flag) => true,
            _ = shutdown.wait_for(|flag| *flag) => return false,
        };
        if woke {
            let wake_at =
                (*lock(&self.last_attempt_start) + self.config.min_wake_spacing).min(backoff_end);
            tokio::select! {
                () = sleep_until(wake_at) => {}
                _ = shutdown.wait_for(|flag| *flag) => return false,
            }
        }
        if *shutdown.borrow() {
            return false;
        }
        self.wake.send_replace(false);
        true
    }

    pub(super) fn wake_reconnect_loop(&self) {
        self.wake.send_replace(true);
    }

    pub(super) fn settle_connect(&self) {
        self.connect_in_flight.store(false, Ordering::SeqCst);
        self.connect_settled
            .send_modify(|number| *number = number.wrapping_add(1));
    }

    pub(super) fn prepare_welcome_state(&self, node: &str) {
        *lock(&self.server) = Server {
            negotiated_format: format::JSON.to_owned(),
            current_host: node.to_owned(),
            ..Server::default()
        };
    }

    pub(super) fn report_failure(&self, text: &str) {
        self.quiet_handoff.store(false, Ordering::SeqCst);
        self.consecutive_handoffs.store(0, Ordering::SeqCst);
        let attempt = self.reconnect_attempt.load(Ordering::SeqCst);
        if self.was_connected.load(Ordering::SeqCst) || attempt == 0 {
            self.console.log_warn(Component::Mesh, text);
        } else {
            self.log.line(&format!(
                "[mesh] reconnect attempt {attempt} failed: {text}"
            ));
        }
        self.console_disconnected();
    }

    pub(super) fn console_disconnected(&self) {
        if self.was_connected.swap(false, Ordering::SeqCst) && !*self.shutdown.borrow() {
            *lock(&self.console_outage) = Some(Self::now());
            self.console
                .event(vrcr_shared::console::Notice::Disconnected);
        }
    }

    pub(super) fn console_connected(&self) {
        self.was_connected.store(true, Ordering::SeqCst);
        if self.quiet_handoff.swap(false, Ordering::SeqCst) {
            self.log
                .line("[mesh] reconnected seamlessly after server handoff");
            return;
        }
        let message = lock(&self.console_outage).take().map_or_else(
            || "Connected to the server.".to_owned(),
            |start| {
                format!(
                    "Connected again after {}.",
                    vrcr_shared::console::connection_duration(start.elapsed())
                )
            },
        );
        self.console
            .notice(vrcr_shared::console::Color::Gray, &message);
    }

    pub(super) async fn attempt(self: &Arc<Self>, shutdown: &mut watch::Receiver<bool>) -> Attempt {
        let node = self.config.proxy_host.clone();
        self.prepare_welcome_state(&node);
        let url = (self.config.url_for_host)(&node);
        let upgrade_headers = connect::UpgradeHeaders {
            client_id: (!self.client_id.is_empty()).then(|| self.client_id.clone()),
            welcome_hash: self
                .welcome_cache
                .get(&node)
                .and_then(|entry| entry.welcome_hash),
        };
        self.connect_in_flight.store(true, Ordering::SeqCst);
        let mut probe = Probe::default();
        let started = Self::now();
        let connect_deadline = tokio::time::Instant::now() + self.config.connect_deadline;
        let outcome = tokio::select! {
            result = timeout_at(
                connect_deadline,
                connect::open_with_headers(
                    &url,
                    &self.config.user_agent,
                    &upgrade_headers,
                    connect_deadline,
                    || self.tls_config(),
                    &mut probe,
                ),
            ) => Some(result),
            _ = shutdown.wait_for(|flag| *flag) => None,
        };
        *lock(&self.last_probe) = probe;
        let elapsed_ms = started.elapsed().as_millis();
        let opened = match outcome {
            None => {
                self.settle_connect();
                return Attempt::Cancelled;
            }
            Some(Ok(Ok(opened))) => opened,
            Some(Ok(Err(error))) => {
                let text = frames::describe_connect_failure(
                    &node,
                    elapsed_ms,
                    &probe,
                    Some(&error.describe()),
                );
                self.report_failure(&text);
                self.settle_connect();
                return Attempt::Ended(None);
            }
            Some(Err(_)) => {
                let text = frames::describe_connect_failure(&node, elapsed_ms, &probe, None);
                self.report_failure(&text);
                self.settle_connect();
                return Attempt::Ended(None);
            }
        };

        self.log.line(&format!(
            "[mesh] connected in {elapsed_ms} ms{}",
            probe.timings()
        ));
        self.run_opened(shutdown, opened).await
    }

    pub(super) async fn run_opened(
        self: &Arc<Self>,
        shutdown: &mut watch::Receiver<bool>,
        opened: connect::Opened,
    ) -> Attempt {
        let node = self.config.proxy_host.clone();
        let is_v5 = opened.subprotocol.as_deref() == Some(wire::SUBPROTOCOL_V5);
        let is_v4_native =
            is_v5 || opened.subprotocol.as_deref() == Some(wire::SUBPROTOCOL_V4_NATIVE);
        let is_v3 = is_v4_native || should_send_client_hello(opened.subprotocol.as_deref());
        {
            let mut server = lock(&self.server);
            server.is_v3 = is_v3;
            server.is_v4_native = is_v4_native;
            server.is_v5 = is_v5;
            if is_v4_native {
                server.is_msgpack = true;
                server.negotiated_format = format::MSGPACK.to_owned();
            }
        }
        self.log.line(&format!(
            "[mesh][v3] negotiated subprotocol={} v3={is_v3} deflate-offered=false v4-native={is_v4_native} v5={is_v5}",
            opened.subprotocol.as_deref().unwrap_or("<none>")
        ));

        let (sink, stream) = opened.socket.split();
        let link = Arc::new(Link::new(sink));
        *lock(&self.current) = Some(Arc::clone(&link));
        if is_v3
            && !is_v4_native
            && let Err(text) = self.send_client_hello(&link, &node).await
        {
            let reason = format!(
                "client_hello send failed: {}",
                sanitize_for_console(&text, 160)
            );
            self.log.line(&format!("[mesh][v3] {reason}"));
            self.report_failure(&reason);
            self.finish_link(&link);
            return Attempt::Ended(None);
        }
        if is_v4_native {
            self.prime_v4_cached_state(&link, &node);
        }
        self.console_connected();
        *lock(&self.last_pong) = Some(Self::now());
        self.arm_welcome(&link);
        self.console
            .log_write(Component::Mesh, &format!("connected node={node}"));

        let pumped = tokio::select! {
            result = self.pump(&link, stream) => Some(result),
            _ = shutdown.wait_for(|flag| *flag) => None,
        };
        let mut notify_disconnect = true;
        match &pumped {
            Some(CloseOutcome::GoingAway { reason }) => {
                let text = if reason.is_empty() {
                    "-"
                } else {
                    reason.as_str()
                };
                self.console.log_write(
                    Component::Mesh,
                    &format!(
                        "server handoff (close code=1001 reason={})",
                        sanitize_for_console(text, 120)
                    ),
                );
                let stayed_up = link.was_ready.load(Ordering::SeqCst)
                    && lock(&self.link_ready_at)
                        .is_some_and(|instant| instant.elapsed() >= self.config.stable_link_after);
                if stayed_up {
                    self.consecutive_handoffs.store(0, Ordering::SeqCst);
                }
                let handoffs = self.consecutive_handoffs.fetch_add(1, Ordering::SeqCst) + 1;
                if link.was_ready.load(Ordering::SeqCst) && handoffs <= MAX_QUIET_HANDOFFS {
                    self.quiet_handoff.store(true, Ordering::SeqCst);
                    notify_disconnect = false;
                } else {
                    self.quiet_handoff.store(false, Ordering::SeqCst);
                }
            }
            Some(CloseOutcome::Clean { code, reason }) => {
                self.quiet_handoff.store(false, Ordering::SeqCst);
                self.consecutive_handoffs.store(0, Ordering::SeqCst);
                let code_text = code.map_or_else(|| "none".to_owned(), |value| value.to_string());
                let reason_text = if reason.is_empty() {
                    "-"
                } else {
                    reason.as_str()
                };
                self.console.log_write(
                    Component::Mesh,
                    &format!(
                        "disconnected (clean close code={code_text} reason={})",
                        sanitize_for_console(reason_text, 120)
                    ),
                );
            }
            Some(CloseOutcome::Error(text)) => {
                self.report_failure(&format!(
                    "disconnected (error): {}",
                    sanitize_for_console(text, 160)
                ));
                notify_disconnect = false;
            }
            None => {
                self.quiet_handoff.store(false, Ordering::SeqCst);
            }
        }
        if notify_disconnect {
            self.console_disconnected();
        }
        self.finish_link(&link);
        match pumped {
            None => Attempt::Cancelled,
            Some(_) => Attempt::Ended(Some(link)),
        }
    }

    fn finish_link(&self, link: &Arc<Link>) {
        self.mark_link_down(link);
        self.settle_connect();
        link.settle_welcome();
        link.open.store(false, Ordering::SeqCst);
        let mut current = lock(&self.current);
        if current
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, link))
        {
            *current = None;
        }
    }

    pub(super) async fn send_client_hello(&self, link: &Link, node: &str) -> Result<(), String> {
        let hash = self
            .welcome_cache
            .get(node)
            .and_then(|entry| entry.welcome_hash);
        let hello = ClientHelloFrame {
            action: action::CLIENT_HELLO.to_owned(),
            welcome_hash: hash.clone(),
            client_id: self.client_id.clone(),
            accept_formats: Some(
                format::PREFERENCE
                    .iter()
                    .map(|field| (*field).to_owned())
                    .collect(),
            ),
            ..Default::default()
        };
        let text = serde_json::to_string(&hello)
            .map_err(|error| format!("serialize client hello: {error}"))?;
        self.send_text(link, text).await?;
        self.log.line(&format!(
            "[mesh][v3] client_hello sent node={node} hash={}",
            hash.as_deref().unwrap_or("null")
        ));
        Ok(())
    }

    pub(super) fn arm_welcome(self: &Arc<Self>, link: &Arc<Link>) {
        let inner = Arc::clone(self);
        let link = Arc::clone(link);
        let wait = self.config.welcome_timeout;
        tokio::spawn(async move {
            let mut receiver = link.welcome.subscribe();
            let settled = tokio::select! {
                _ = receiver.wait_for(|flag| *flag) => true,
                () = sleep(wait) => false,
            };
            if !settled && link.settle_welcome() {
                {
                    let mut guard = lock(&inner.server);
                    if guard.protocol_version == 0 {
                        guard.protocol_version = 1;
                    }
                }
                inner
                    .log
                    .line("[mesh] no welcome within 1s -- assuming v1 server");
            }
            inner.mark_link_ready(&link);
        });
    }

    pub(super) fn mark_link_ready(&self, link: &Arc<Link>) {
        if !link.is_open() {
            return;
        }
        *lock(&self.link_ready_at) = Some(Self::now());
        link.was_ready.store(true, Ordering::SeqCst);
        self.wake.send_replace(false);
        *lock(&self.ready) = Some(Arc::clone(link));
        self.link_ready
            .send_modify(|number| *number = number.wrapping_add(1));
        self.settle_connect();
    }

    pub(super) fn mark_link_down(&self, link: &Arc<Link>) {
        {
            let mut ready = lock(&self.ready);
            if ready
                .as_ref()
                .is_some_and(|ready_link| Arc::ptr_eq(ready_link, link))
            {
                *ready = None;
            }
        }
        if link.was_ready.load(Ordering::SeqCst) {
            *lock(&self.link_down_since) = Self::now();
        }
        link.down.send_replace(true);
    }

    pub(super) fn prime_v4_cached_state(&self, link: &Arc<Link>, node: &str) {
        let Some(entry) = self.welcome_cache.get(node) else {
            return;
        };
        let is_v5 = lock(&self.server).is_v5;
        let max_version = if is_v5 {
            wire::CLIENT_PROTOCOL_VERSION_V5
        } else {
            wire::CLIENT_PROTOCOL_VERSION
        };
        let negotiated = entry.protocol_version.clamp(1, max_version);
        {
            let mut server = lock(&self.server);
            server.protocol_version = negotiated;
            server.node = entry.node.clone();
            server.features = entry.features.clone();
            server.warp_active = entry.warp_active;
            server.server_version = entry.server_version.clone();
            server.yt_dlp_version = entry.yt_dlp_version.clone();
        }
        self.apply_first_party(
            entry.features.as_deref(),
            entry.first_party_hosts.as_deref(),
            entry.playback_proxy_paths.as_deref(),
        );
        self.apply_native_fallback(entry.native_fallback_hosts.as_deref());
        self.mark_link_ready(link);
    }

    pub(super) async fn send_text(&self, link: &Link, text: String) -> Result<bool, String> {
        self.send_message(link, Message::text(text)).await
    }

    pub(super) async fn send_binary(&self, link: &Link, bytes: Vec<u8>) -> Result<bool, String> {
        self.send_message(link, Message::Binary(bytes.into())).await
    }

    async fn send_message(&self, link: &Link, message: Message) -> Result<bool, String> {
        if !link.is_open() {
            return Ok(false);
        }
        let deadline = Self::now() + self.config.send_deadline;
        let Ok(mut sink) = timeout_at(deadline, link.sink.lock()).await else {
            self.log.line(&format!(
                "[mesh] send skipped: another send has been stuck for over {}s",
                secs(self.config.send_deadline)
            ));
            return Ok(false);
        };
        if !link.is_open() {
            return Ok(false);
        }
        match timeout_at(deadline, sink.send(message)).await {
            Ok(Ok(())) => Ok(true),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => {
                self.console.log_warn(
                    Component::Mesh,
                    &format!(
                        "send stalled for {}s; dropping the connection to reconnect",
                        secs(self.config.send_deadline)
                    ),
                );
                link.abort();
                Ok(false)
            }
        }
    }

    pub(super) async fn pump(
        self: &Arc<Self>,
        link: &Arc<Link>,
        mut stream: SplitStream<Socket>,
    ) -> CloseOutcome {
        let _heartbeat = AbortOnDrop(tokio::spawn(Arc::clone(self).heartbeat(Arc::clone(link))));
        let mut abort = link.abort.subscribe();
        loop {
            let next = tokio::select! {
                _ = abort.wait_for(|flag| *flag) => {
                    return CloseOutcome::Error("connection aborted".to_owned());
                }
                result = stream.next() => result,
            };
            let message = match next {
                None => {
                    return CloseOutcome::Error(
                        "connection closed without a close frame".to_owned(),
                    );
                }
                Some(Err(error)) => return CloseOutcome::Error(error.to_string()),
                Some(Ok(message)) => message,
            };
            *lock(&self.last_inbound) = Some(Self::now());
            match message {
                Message::Text(utf8_bytes) => {
                    self.dispatch_text(Some(link), utf8_bytes.as_str().as_bytes())
                        .await
                }
                Message::Binary(bytes) => {
                    if self.is_msgpack() {
                        self.dispatch_binary(Some(link), &bytes).await;
                    } else {
                        self.console.log_warn(
                            Component::Mesh,
                            "unexpected Binary frame on json-negotiated connection -- aborting + reconnecting",
                        );
                        link.abort();
                        return CloseOutcome::Clean {
                            code: None,
                            reason: "unexpected binary frame".to_owned(),
                        };
                    }
                }
                Message::Close(frame) => {
                    return match frame {
                        Some(frame) if frame.code == CloseCode::Away => CloseOutcome::GoingAway {
                            reason: frame.reason.to_string(),
                        },
                        Some(frame) => CloseOutcome::Clean {
                            code: Some(u16::from(frame.code)),
                            reason: frame.reason.to_string(),
                        },
                        None => CloseOutcome::Clean {
                            code: None,
                            reason: String::new(),
                        },
                    };
                }
                _ => {}
            }
        }
    }
}
