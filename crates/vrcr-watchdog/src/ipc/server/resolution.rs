use super::delivery::Delivery;
use super::*;

impl<MeshClient: Mesh> Ipc<MeshClient> {
    pub(super) async fn resolve<Pipe: AsyncWrite + Unpin>(
        &self,
        pipe: &mut Pipe,
        mut request: ResolveRequest,
        started: Instant,
    ) {
        let id = request.id.clone();
        let mut trace = crate::diagnostics::resolve::ResolveTrace::new(
            &request,
            &self.stats.playback,
            &self.console,
        );
        self.stats
            .playback
            .resolver_origin(&id, &self.mesh.current_node_host());
        let mut correlation_id = request.correlation_id.clone();
        if request.action != action::RESOLVE {
            self.console.log_warn(
                Component::Ipc,
                &format!(
                    "rejecting request id={id} action={} -- only \"resolve\" is accepted on this pipe",
                    sanitize_for_console(&request.action, 32)
                ),
            );
            trace.reason = "invalid_request";
            trace.sent = "fallback_native";
            framing::write_fallback(pipe, &id, fallback::INTERNAL_ERROR).await;
            return;
        }
        if !matches!(request.player, Some(Player::AvPro | Player::Unity)) {
            self.console.log_warn(
                Component::Ipc,
                &format!(
                    "rejecting request id={id}{} player={} -- must be \"avpro\" or \"unity\" (case-sensitive)",
                    correlation_id_suffix(correlation_id.as_deref()),
                    request.player.map(Player::as_str).unwrap_or("<null>")
                ),
            );
            trace.reason = "invalid_request";
            trace.sent = "fallback_native";
            framing::write_fallback(pipe, &id, fallback::INTERNAL_ERROR).await;
            return;
        }

        self.stats
            .playback
            .record_resolve_request(&request.url, SystemTime::now());

        let mut budget_ms = i32::try_from(PER_REQUEST_TIMEOUT.as_millis())
            .expect("request timeout fits milliseconds");
        let mut deadline = started + PER_REQUEST_TIMEOUT;
        if let Some(wrapper_ms) = request.wrapper_deadline_ms {
            budget_ms = effective_budget_ms(wrapper_ms);
            deadline = Instant::now()
                + Duration::from_millis(
                    u64::try_from(budget_ms).expect("request budget is positive"),
                );
            self.log.line(&format!(
                "[ipc] honoring wrapper_deadline_ms id={id} wrapper_deadline_ms={wrapper_ms} effective_ms={budget_ms}"
            ));
        }

        self.route_by_player_history(&mut request);

        if request.player == Some(Player::AvPro) && request.accept_codecs.is_some() {
            let verified = (self.verified_codecs)();
            request.accept_codecs = Some(
                wire::build_accept_codecs(verified.as_deref())
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            );
        }
        if profile::apply_default_quality_cap(&mut request) {
            self.log.line(&format!(
                "[ipc] capped VRChat's height request to {DEFAULT_MAX_HEIGHT}p id={id}"
            ));
        }

        let host = bare_host(&request.url);
        let via_lh_yt = framing::is_localhost_youtube_url(&request.url);
        let player_label = framing::player_label(&request);
        self.stats.record_resolve(via_lh_yt);
        let node_host = self.mesh.current_node_host();
        let hint = self.hint.as_deref();

        let first_party = self.is_first_party_playback(&request.url);
        let adult_source = !first_party && vrcr_shared::adult::is_adult_url(&request.url);
        if adult_source && !self.allow_adult.is_enabled() {
            self.answer_adult_disabled(pipe, &mut trace, &host, correlation_id.as_deref())
                .await;
            return;
        }
        if adult_source {
            request.allow_adult = Some(true);
        }
        if !first_party && self.is_native_fallback_host(&request.url) {
            self.answer_native_fallback(pipe, &mut trace, &host, correlation_id.as_deref())
                .await;
            return;
        }

        if (!first_party || request.player == Some(Player::Unity))
            && hint.is_some_and(|hint| hint.should_prefer_og(&request.url))
        {
            self.console.skipped(&host, "prior_load_failure", None);
            framing::write_fallback(pipe, &id, og_reason::PRIOR_LOAD_FAILURE).await;
            trace.fallback("prior_load_failure");
            self.console.log_write(
                Component::Ipc,
                &format!(
                    "og-fallback (prior load_failure) id={id}{} host={host}",
                    correlation_id_suffix(correlation_id.as_deref())
                ),
            );
            return;
        }

        if first_party {
            let frame = ResolveResponse {
                action: action::RESOLVED.to_owned(),
                id: id.clone(),
                url: Some(request.url.clone()),
                ..ResolveResponse::default()
            };
            if let Ok(frame) = serde_json::to_vec(&frame)
                && self
                    .deliver_frame(
                        pipe,
                        &request,
                        &frame,
                        &mut trace,
                        Delivery {
                            correlation: correlation_id.as_deref(),
                            ..Delivery::default()
                        },
                    )
                    .await
            {
                self.console.log_write(
                    Component::Ipc,
                    &format!(
                        "first-party playback URL passed through id={id}{} host={host}",
                        correlation_id_suffix(correlation_id.as_deref())
                    ),
                );
            }
            return;
        }

        let mut is_probe = false;
        let mut og_rescue = false;
        if let Some(gate) = self.health.as_deref() {
            let (paused, shift) = gate.should_short_circuit(self.mesh.is_connected(), &request.url);
            if shift == Transition::Closed {
                self.console.resolver_restored();
                self.console.log_success(
                    Component::Ipc,
                    "resolver restored -- mesh resolving re-enabled",
                );
            }
            og_rescue = paused
                && hint.is_some_and(|fallback_hint| fallback_hint.is_og_blocked(&request.url));
            if og_rescue {
                self.console.log_write(
                    Component::Ipc,
                    &format!(
                        "resolver paused, resolving anyway because VRChat's own resolver is blocked on this link id={id}{} host={host}",
                        correlation_id_suffix(correlation_id.as_deref())
                    ),
                );
            } else if paused {
                if let Some(frame) = self.local_frame(&request, &id, deadline).await {
                    self.console.resolve_outcome(&Outcome {
                        host: &host,
                        player: &player_label,
                        height: response_height(&frame),
                        status: ResolveStatus::Local,
                        via_cache: false,
                        via_lh_yt,
                        elapsed: started.elapsed(),
                        reason: None,
                        public_message: None,
                    });
                    self.deliver_frame(
                        pipe,
                        &request,
                        &frame,
                        &mut trace,
                        Delivery {
                            correlation: correlation_id.as_deref(),
                            ..Delivery::default()
                        },
                    )
                    .await;
                    self.console.log_write(
                        Component::Ipc,
                        &format!(
                            "local resolve (resolver paused) id={id}{} host={host}",
                            correlation_id_suffix(correlation_id.as_deref())
                        ),
                    );
                    return;
                }
                self.console.skipped(&host, "resolver_paused", None);
                framing::write_fallback(pipe, &id, og_reason::RESOLVER_UNHEALTHY).await;
                trace.fallback("resolver_paused");
                self.console.log_write(
                    Component::Ipc,
                    &format!(
                        "og-fallback (resolver paused) id={id}{} host={host}",
                        correlation_id_suffix(correlation_id.as_deref())
                    ),
                );
                return;
            }
            is_probe = gate.awaiting_probe_verdict(&request.url);
        }

        let mut outcome = "?".to_owned();
        let mut server_reason: Option<String> = None;
        let mut public_message = None;
        let mut height = None;
        let mut via_cache = false;
        let mut via_local = false;
        let mut failure: Option<Failure> = None;

        let cached = if is_probe {
            None
        } else {
            self.cache.as_deref().and_then(|cache| {
                cache.lookup_attributed(&Key::for_request(&node_host, &request), &request.id)
            })
        };

        if let Some((hit, candidate)) = cached {
            height = response_height(&hit.frame);
            let delivered = self
                .deliver_frame(
                    pipe,
                    &request,
                    &hit.frame,
                    &mut trace,
                    Delivery {
                        correlation: hit.correlation_id.as_deref().or(correlation_id.as_deref()),
                        candidate: Some(candidate),
                        cached: true,
                    },
                )
                .await;
            outcome = hit.action;
            server_reason = hit.reason;
            public_message = hit.public_message;
            via_cache = true;
            self.stats.record_cache_hit();
            self.log.line(&format!(
                "[resolve-cache] hit id={id} host={host} bytes={}",
                hit.frame.len()
            ));
            if delivered {
                self.mesh.send_playback_feedback(Feedback {
                    url: request.url.clone(),
                    kind: feedback::CACHE_PLAY,
                    ms_since_open: 0,
                    delivered_height: None,
                    detail: None,
                    correlation_id: Some(
                        correlation_id
                            .clone()
                            .filter(|correlation| !correlation.is_empty())
                            .unwrap_or_else(|| id.clone()),
                    ),
                    source_url: Some(request.url.clone()),
                    signals: None,
                });
            }
        } else {
            if request
                .correlation_id
                .as_deref()
                .unwrap_or_default()
                .is_empty()
                && caller_opted_into_v2(&request)
            {
                request.correlation_id = Some(request.id.clone());
                correlation_id = request.correlation_id.clone();
            }
            match self
                .resolve_with_retries(&mut request, deadline, correlation_id.as_deref())
                .await
            {
                Ok(result) if native_fallback::is_native_fallback_reply(&result) => {
                    self.answer_native_fallback(pipe, &mut trace, &host, correlation_id.as_deref())
                        .await;
                    return;
                }
                Ok(result) if native_fallback::is_adult_disabled_reply(&result) => {
                    self.answer_adult_disabled(pipe, &mut trace, &host, correlation_id.as_deref())
                        .await;
                    return;
                }
                Ok(result) => {
                    let mut parsed = self.parse_mesh_response(&result, &node_host, &id);
                    let candidate = (result.action == action::RESOLVED && !node_host.is_empty())
                        .then(|| {
                            parsed.as_ref().and_then(|response| {
                                self.store_in_cache_parsed(
                                    &request, &node_host, response, &id, &host,
                                )
                            })
                        })
                        .flatten();
                    let shim_frame = parsed.as_mut().and_then(|response| {
                        super::delivery::caller_frame(
                            response,
                            &result.frame,
                            &id,
                            &mut public_message,
                        )
                    });
                    let local = if result.action == action::FALLBACK_NATIVE {
                        self.local_frame(&request, &id, deadline).await
                    } else {
                        None
                    };
                    via_local = local.is_some();
                    trace.retried = request.id != trace.request.id;
                    outcome = result.action;
                    server_reason = result.reason;
                    let (frame, parsed_for_delivery) = match local.as_deref() {
                        Some(local_frame) => (
                            local_frame,
                            serde_json::from_slice::<ResolveResponse>(local_frame).ok(),
                        ),
                        None => (shim_frame.as_deref().unwrap_or(&result.frame), parsed),
                    };
                    height = parsed_for_delivery
                        .as_ref()
                        .and_then(|response| response.resolved_height);
                    self.deliver_frame_parsed(
                        pipe,
                        &request,
                        frame,
                        parsed_for_delivery.as_ref(),
                        &mut trace,
                        Delivery {
                            correlation: correlation_id.as_deref(),
                            candidate,
                            cached: false,
                        },
                    )
                    .await;
                }
                Err(failed) => failure = Some(failed),
            }
        }

        let fail_reason = failure.as_ref().map(Failure::reason);
        if let Some(reason) = fail_reason {
            trace.reason = reason;
            trace.sent = "fallback_native";
            trace.retried = request.id != trace.request.id;
            outcome = format!("{}/{reason}", action::FALLBACK_NATIVE);
            let local = if matches!(failure, Some(Failure::Internal)) {
                self.local_frame(&request, &id, deadline).await
            } else {
                None
            };
            match local {
                Some(frame) => {
                    via_local = true;
                    height = response_height(&frame);
                    self.deliver_frame(
                        pipe,
                        &request,
                        &frame,
                        &mut trace,
                        Delivery {
                            correlation: correlation_id.as_deref(),
                            ..Delivery::default()
                        },
                    )
                    .await;
                }
                None => framing::write_fallback(pipe, &id, reason).await,
            }
            (self.report_fallback)(&request, reason);
        } else if !via_local
            && outcome == action::FALLBACK_NATIVE
            && let Some(reason) = server_reason.as_deref().filter(|reason| !reason.is_empty())
        {
            (self.report_fallback)(&request, reason);
        }

        let (status, reason_for_line) = if via_local {
            (
                ResolveStatus::Local,
                fail_reason
                    .map(str::to_owned)
                    .or_else(|| server_reason.clone()),
            )
        } else if outcome == action::RESOLVED {
            (ResolveStatus::Resolved, None)
        } else if let Some(text) = fail_reason {
            (ResolveStatus::Failed, Some(text.to_owned()))
        } else if outcome == action::FALLBACK_NATIVE {
            (
                ResolveStatus::Fallback,
                Some(
                    server_reason
                        .clone()
                        .filter(|text| !text.is_empty())
                        .unwrap_or_else(|| "unspecified".to_owned()),
                ),
            )
        } else {
            (ResolveStatus::Unexpected, Some(outcome.clone()))
        };
        let elapsed = started.elapsed();
        self.stats
            .performance
            .record_resolve(status, via_cache, elapsed);
        self.console.resolve_outcome(&Outcome {
            host: &host,
            height,
            player: &player_label,
            status,
            via_cache,
            via_lh_yt,
            elapsed,
            reason: reason_for_line.as_deref(),
            public_message: public_message.as_deref(),
        });

        if let Some(gate) = self.health.as_deref()
            && !via_cache
            && !og_rescue
        {
            let healthy =
                is_healthy_outcome(fail_reason, &outcome, server_reason.as_deref(), budget_ms);
            match gate.record_resolve_outcome(
                &request.url,
                crate::health::ResolveOutcome {
                    healthy,
                    resolved: outcome == action::RESOLVED,
                },
            ) {
                Transition::Opened => {
                    self.console.resolver_paused();
                    self.console.log_warn(
                    Component::Ipc,
                    &format!(
                        "resolver paused -- {} resolves failed in a row; VRChat's own resolver takes over while the connection recovers",
                        health::OPEN_THRESHOLD
                    ),
                )
                }
                Transition::Closed => {
                    self.console.resolver_restored();
                    self.console.log_success(
                        Component::Ipc,
                        "resolver restored -- mesh resolving re-enabled",
                    )
                }
                Transition::None => {}
            }
        }
    }

    async fn local_frame(
        &self,
        request: &ResolveRequest,
        id: &str,
        deadline: Instant,
    ) -> Option<Vec<u8>> {
        let step = self.local.as_deref()?;
        if request.player != Some(Player::AvPro) || !step.covers(&request.url) {
            return None;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining < local::MIN_BUDGET {
            self.log
                .line(&format!("[local] skipped id={id} reason=no_time"));
            return None;
        }
        let budget = (remaining - local::BUDGET_RESERVE).min(local::MAX_BUDGET);
        let started = Instant::now();
        let ask = Ask {
            url: &request.url,
            max_height: request.max_height,
        };
        let attempt = tokio::time::timeout(budget, step.play(ask)).await;
        let elapsed_ms = started.elapsed().as_millis();
        let play = match attempt {
            Ok(Ok(play)) => play,
            Ok(Err(reason)) => {
                self.log.line(&format!(
                    "[local] skipped id={id} reason={reason} elapsed_ms={elapsed_ms}"
                ));
                return None;
            }
            Err(_) => {
                self.log.line(&format!(
                    "[local] skipped id={id} reason=timeout elapsed_ms={elapsed_ms}"
                ));
                return None;
            }
        };
        self.log.line(&format!(
            "[local] resolved id={id} height={} elapsed_ms={elapsed_ms}",
            play.height
        ));
        let frame = ResolveResponse {
            action: action::RESOLVED.to_owned(),
            id: id.to_owned(),
            url: Some(play.url),
            engine: Some(local::ENGINE.to_owned()),
            protocol: Some("hls".to_owned()),
            video_codec: Some("h264".to_owned()),
            audio_codec: play.audio_codec.map(|_| "aac".to_owned()),
            resolved_height: i32::try_from(play.height).ok(),
            ..ResolveResponse::default()
        };
        serde_json::to_vec(&frame).ok()
    }

    pub(super) async fn resolve_with_retries(
        &self,
        request: &mut ResolveRequest,
        deadline: Instant,
        correlation_id: Option<&str>,
    ) -> Result<MeshResult, Failure> {
        let id = request.id.clone();
        let mut result = self.ask_mesh(request, deadline).await?;
        let mut retries = 0u32;
        loop {
            let remaining = remaining_ms(deadline);
            if result.action != action::FALLBACK_NATIVE
                || !retry::should_retry(result.reason.as_deref(), retries, remaining)
            {
                return Ok(result);
            }
            let Some(delay_ms) = retry::retry_delay_ms(
                result.reason.as_deref(),
                result.retry_after_ms,
                retries,
                remaining,
            ) else {
                self.log.line(&format!(
                    "[ipc] retry skipped id={id}{} retry_after_ms={} -- forwarding fallback",
                    correlation_id_suffix(correlation_id),
                    result
                        .retry_after_ms
                        .map(|number| number.to_string())
                        .unwrap_or_default()
                ));
                return Ok(result);
            };
            self.log.line(&format!(
                "[ipc] retry id={id}{} reason={} attempt={} delay_ms={delay_ms}",
                correlation_id_suffix(correlation_id),
                sanitize_for_console(result.reason.as_deref().unwrap_or("?"), 32),
                retries + 2
            ));
            let wake = Instant::now() + Duration::from_millis(u64::try_from(delay_ms).unwrap_or(0));
            if wake >= deadline {
                tokio::time::sleep_until(deadline).await;
                return Ok(result);
            }
            tokio::time::sleep_until(wake).await;
            request.id = uuid::Uuid::new_v4().simple().to_string();
            retries += 1;
            result = self.ask_mesh(request, deadline).await?;
        }
    }

    pub(super) async fn ask_mesh(
        &self,
        request: &ResolveRequest,
        deadline: Instant,
    ) -> Result<MeshResult, Failure> {
        match tokio::time::timeout_at(deadline, self.mesh.resolve(request, deadline)).await {
            Ok(Ok(mesh_result)) => Ok(mesh_result),
            Ok(Err(_)) => Err(Failure::Internal),
            Err(_) => Err(Failure::Deadline),
        }
    }
}

fn response_height(frame: &[u8]) -> Option<i32> {
    serde_json::from_slice::<ResolveResponse>(frame)
        .ok()?
        .resolved_height
}
