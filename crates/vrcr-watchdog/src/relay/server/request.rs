use super::*;
use crate::relay::upstream::UpstreamError;
use crate::stats::RelayKind;
use http::header::{IF_MODIFIED_SINCE, IF_NONE_MATCH};

const DIRECT_HEADER_DEADLINE: Duration = Duration::from_secs(3);

pub(super) async fn handle(
    inner: Arc<Inner>,
    request: Request<Incoming>,
    abort: CancellationToken,
) -> Response<Body> {
    let started = Instant::now();
    let request_id = inner.next_id("relay");
    let path = request.uri().path().to_owned();
    inner.dependencies.activity.record(&path);
    if inner.in_flight.fetch_add(1, Ordering::SeqCst) >= MAX_IN_FLIGHT {
        inner.in_flight.fetch_sub(1, Ordering::SeqCst);
        return inner.reject(
            &request,
            &request_id,
            StatusCode::SERVICE_UNAVAILABLE,
            "connection_limit",
            started,
        );
    }
    let guard = InFlight(std::sync::Arc::clone(&inner));
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD {
        let mut response = inner.reject(
            &request,
            &request_id,
            StatusCode::METHOD_NOT_ALLOWED,
            "method_refused",
            started,
        );
        response
            .headers_mut()
            .insert(ALLOW, HeaderValue::from_static("GET, HEAD"));
        return response;
    }
    if request.headers().contains_key(ORIGIN) {
        return inner.reject(
            &request,
            &request_id,
            StatusCode::FORBIDDEN,
            "origin_refused",
            started,
        );
    }
    let host = request
        .headers()
        .get(HOST)
        .and_then(|header| header.to_str().ok());
    if !security::is_allowed_host_header(host, inner.port) {
        return inner.reject(
            &request,
            &request_id,
            StatusCode::FORBIDDEN,
            "host_refused",
            started,
        );
    }
    if !targets::is_play_path(&path) || crate::relay::activity::play_id(&path).is_none() {
        return inner.reject(
            &request,
            &request_id,
            StatusCode::NOT_FOUND,
            "route_missing",
            started,
        );
    }
    if let Some(token) = crate::local::token(&path) {
        let manifest = inner.dependencies.manifests.get(token);

        return match manifest {
            Some(body) => {
                if method == Method::GET {
                    inner
                        .dependencies
                        .activity
                        .record_get(&path, (inner.dependencies.now)());
                }
                let size = u64::try_from(body.len()).unwrap_or(u64::MAX);
                let shape = manifest::LocalizeResult {
                    bytes_in: size,
                    bytes_out: size,
                    kind: manifest::PlaylistKind::Master,
                    ..Default::default()
                }
                .shape();
                inner.record_hitch(&TimingSample {
                    suppressed: false,
                    recovery: false,
                    retry_reason: None,
                    request_id,
                    stream_id: String::new(),
                    player_status: 200,
                    playlist_shape: Some(shape),
                    method: method.to_string(),
                    local_path: path.clone(),
                    target_url: String::new(),
                    status: 200,
                    header_ms: ms(started.elapsed()),
                    total_ms: ms(started.elapsed()),
                    bytes_sent: if method == Method::HEAD { 0 } else { size },
                    media: None,
                    lazy_state: None,
                    lazy_wait_ms: -1,
                    lazy_generator: None,
                    failure: None,
                    cf_ray: None,
                });
                local_manifest(body, method == Method::HEAD)
            }
            None => inner.reject(
                &request,
                &request_id,
                StatusCode::NOT_FOUND,
                "local_manifest_gone",
                started,
            ),
        };
    }
    let raw_query = request.uri().query().unwrap_or_default();
    let query = request
        .uri()
        .query()
        .map_or_else(String::new, |query| format!("?{query}"));
    let target_parameter = query_value(raw_query, "target");
    let (target, target_url, upstream_class) = {
        let policy = inner
            .dependencies
            .policy
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let Some(target) =
            inner
                .targets
                .resolve(&policy, &path, &query, target_parameter.as_deref())
        else {
            return inner.reject(
                &request,
                &request_id,
                StatusCode::BAD_REQUEST,
                "target_missing",
                started,
            );
        };
        let target_url = match security::check_target_url(&policy, &target.url) {
            Ok(url) => url,
            Err(reason) => {
                return inner.reject(
                    &request,
                    &request_id,
                    StatusCode::FORBIDDEN,
                    reason,
                    started,
                );
            }
        };
        let upstream_class = target_url
            .host_str()
            .is_some_and(|host| policy.is_first_party_host(host));
        drop(policy);
        (target, target_url, upstream_class)
    };
    inner
        .dependencies
        .stats
        .record_relay_request(upstream_class);
    if method == Method::GET {
        inner
            .dependencies
            .activity
            .record_get(&path, (inner.dependencies.now)());
    }

    let stream_id = crate::diagnostics::stream_id(&target.url);
    let mut exchange = Exchange {
        retry_attempt: None,
        response_kind: None,
        method: method.clone(),
        path,
        player_query: raw_query.to_owned(),
        target: target.url,
        upstream_class,
        started,
        header_ms: -1,
        status: 0,
        lazy_state: None,
        lazy_wait_ms: -1,
        lazy_generator: None,
        suppressed: false,
        recovery: false,
        retry_reason: None,
        request_id,
        stream_id,
        player_status: 0,
        cf_ray: None,
    };
    inner.dependencies.stats.playback.begin_request(
        &exchange.path,
        &exchange.target,
        &exchange.request_id,
        (inner.dependencies.now)(),
        &inner.dependencies.console,
    );
    let mut outbound = UpstreamRequest {
        method: method.clone(),
        url: target_url,
        headers: headers::forward_request_headers(request.headers()),
    };
    if hls::route(&exchange.path).is_some() {
        headers::retain_playback_headers(&mut outbound.headers);
    }
    let request_kind = hitch::relay_kind_for(&exchange.path, &exchange.target);
    let known_playback_type = request_kind != crate::stats::RelayKind::Other;
    let playback = crate::relay::activity::play_id(&exchange.path)
        .unwrap_or_default()
        .to_owned();
    let key = crate::relay::retry::key(&playback, &exchange.target, &method, &outbound.headers);
    let direct = known_playback_type
        .then(|| inner.slow.direct_origin(&playback, &exchange.target))
        .flatten()
        .map(|url| {
            let mut headers = outbound.headers.clone();
            if url.origin() != outbound.url.origin() {
                super::headers::retain_playback_headers(&mut headers);
            }
            UpstreamRequest {
                method: method.clone(),
                url,
                headers,
            }
        });
    let variant_headers = validators::variant(&outbound.headers);
    outbound.headers.insert(
        "x-request-id",
        HeaderValue::from_str(&exchange.request_id).expect("generated request id"),
    );
    let now = (inner.dependencies.now)();
    let retired = inner.retries.is_retired(&playback, now);
    let cached = inner.retries.get(&key, now);
    let mut prepared_manifest = false;
    let mut response = if retired {
        exchange.suppressed = true;
        exchange.retry_reason = Some(crate::relay::retry::RECREATE.to_owned());
        retry::terminal()
    } else if let Some(answer) = cached {
        exchange.suppressed = true;
        exchange.retry_reason = Some(answer.reason.to_owned());
        retry::response(answer)
    } else {
        exchange.retry_attempt = Some(inner.retries.begin(&key, &playback));
        let deadline = tokio::time::Instant::now() + inner.header_deadline;
        let sent = {
            let mut attempt = HeaderAttempt::new(&inner, &exchange);
            let sent = tokio::select! {
                () = inner.shutdown.cancelled() => {
                    attempt.complete = true;
                    let mut sample = exchange.sample(0, Some("shutdown"));
                    sample.player_status = 503;
                    inner.record_hitch(&sample);
                    return status_only(StatusCode::SERVICE_UNAVAILABLE);
                }
                response = tokio::time::timeout_at(deadline, send_player_response(&inner, direct, outbound, &playback, &exchange, request_kind, deadline)) => response,
            };
            attempt.complete = true;
            sent
        };
        match sent {
            Err(_)
            | Ok(Err(UpstreamError {
                kind: "upstream_timeout",
                ..
            })) => {
                exchange.player_status = 504;
                if upstream_class {
                    report_playback_error(
                        &inner,
                        &exchange,
                        &vrcr_shared::console::PlaybackError::Timeout,
                    );
                }
                inner.record_exchange(&exchange, &exchange.sample(0, Some("upstream_timeout")));
                return status_only(StatusCode::GATEWAY_TIMEOUT);
            }
            Ok(Err(error)) => {
                exchange.player_status = 502;
                if upstream_class {
                    let error = match error.kind {
                        "timeout" => vrcr_shared::console::PlaybackError::Timeout,
                        "connect_error" => vrcr_shared::console::PlaybackError::Unreachable,
                        _ => vrcr_shared::console::PlaybackError::proxy("request_failed"),
                    };
                    report_playback_error(&inner, &exchange, &error);
                }
                inner.record_exchange(&exchange, &exchange.sample(0, Some(error.kind)));
                return status_only(StatusCode::BAD_GATEWAY);
            }
            Ok(Ok((response, prepared))) => {
                prepared_manifest = prepared;
                response
            }
        }
    };
    let playback_error = if !exchange.suppressed
        && upstream_class
        && response.direct
        && (response.status.is_client_error() || response.status.is_server_error())
        && let Some(reason) = response.headers.get("x-vrcr-reason")
    {
        let reason = String::from_utf8_lossy(reason.as_bytes());
        Some(vrcr_shared::console::PlaybackError::proxy(&reason))
    } else {
        None
    };
    let content_type = headers::first_header(&response.headers, "content-type");
    let media_type = if response.status.is_success() {
        content_type.as_deref()
    } else {
        None
    };
    let response_kind = response_kind(&exchange, media_type, request_kind);
    if response.status.is_success() {
        inner.validators.observe(
            &playback,
            &exchange.target,
            variant_headers,
            &response.headers,
            response_kind != RelayKind::Manifest,
        );
    }
    let retry_attempt = exchange.retry_attempt.take();
    if let Some(retry_attempt) = &retry_attempt
        && matches!(response.status.as_u16(), 404 | 410 | 429 | 502 | 503 | 504)
    {
        exchange.status = response.status.as_u16();
        if let Some(id) = headers::first_header(&response.headers, "x-stream-id") {
            exchange.stream_id = crate::diagnostics::token(&id);
        }
        let trusted = response.direct
            && inner
                .dependencies
                .stats
                .playback
                .trusts_origin(&exchange.path, &exchange.target);
        let header_reason = if trusted {
            crate::relay::retry::reason(&response.headers, &[])
        } else {
            "upstream_status"
        };
        let can_inspect = trusted || response_kind != crate::stats::RelayKind::Other;
        let (received, body) = if !can_inspect {
            (response, None)
        } else if method == Method::HEAD || header_reason == crate::relay::retry::RECREATE {
            (response, (method == Method::HEAD).then(Bytes::new))
        } else {
            let mut attempt = HeaderAttempt::new(&inner, &exchange);
            let inspected = tokio::select! {
                () = inner.shutdown.cancelled() => return status_only(StatusCode::SERVICE_UNAVAILABLE),
                inspected = retry::inspect(response) => inspected,
            };
            attempt.complete = true;
            inspected
        };
        response = received;
        let reason = if trusted {
            crate::relay::retry::reason(&response.headers, body.as_deref().unwrap_or_default())
        } else {
            "upstream_status"
        };
        if reason != "upstream_status" || matches!(response.status.as_u16(), 429 | 502 | 503 | 504)
        {
            exchange.retry_reason = Some(reason.to_owned());
        }
        if reason == crate::relay::retry::RECREATE {
            if retry_attempt
                .while_current(|| inner.retire(&mut exchange, &playback))
                .is_some()
            {
                response = retry::terminal();
            }
        } else if let Some(body) = body
            && (response_kind != crate::stats::RelayKind::Other || reason != "upstream_status")
        {
            let now = (inner.dependencies.now)();
            if let Some(delay) =
                crate::relay::retry::delay(response.status.as_u16(), reason, &response.headers, now)
            {
                let answer = crate::relay::retry::Answer {
                    status: response.status,
                    headers: response.headers.clone(),
                    body,
                    reason,
                    until: now + delay,
                };
                retry_attempt.failed(answer, now);
            }
        }
    }
    exchange.retry_attempt = retry_attempt;
    if (response.status.is_client_error() || response.status.is_server_error())
        && let Some(error) = playback_error
    {
        report_playback_error(&inner, &exchange, &error);
    }
    exchange.header_ms = ms(exchange.started.elapsed());
    if exchange.status == 0 {
        exchange.status = response.status.as_u16();
    }
    exchange.player_status = response.status.as_u16();
    if let Some(id) = headers::first_header(&response.headers, "x-stream-id") {
        exchange.stream_id = crate::diagnostics::token(&id);
    }
    exchange.cf_ray = (!exchange.suppressed).then(|| response.cf_ray()).flatten();
    exchange.lazy_state = headers::first_header(&response.headers, "x-lazy-hls");
    exchange.lazy_wait_ms = headers::long_header(&response.headers, "x-lazy-hls-wait-ms");
    exchange.lazy_generator = headers::first_header(&response.headers, "x-lazy-hls-generator");

    exchange.response_kind = Some(response_kind);
    if method == Method::GET && response_kind == crate::stats::RelayKind::Manifest {
        let localize = prepared_manifest
            || tokio::select! {
                () = inner.shutdown.cancelled() => return status_only(StatusCode::SERVICE_UNAVAILABLE),
                localize = prepare_manifest(&mut response, inner.manifest_deadline) => localize,
            };
        if localize {
            let policy = inner
                .dependencies
                .policy
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            response.status = StatusCode::OK;
            exchange.player_status = StatusCode::OK.as_u16();
            return respond_manifest(
                &inner,
                exchange,
                response,
                policy,
                content_type,
                guard,
                abort,
            );
        }
    }
    let has_body = method != Method::HEAD
        && !matches!(
            response.status,
            StatusCode::NOT_MODIFIED | StatusCode::NO_CONTENT
        );
    respond_stream(
        &inner,
        exchange,
        response,
        content_type,
        has_body,
        guard,
        abort,
    )
}

fn report_playback_error(
    inner: &Inner,
    exchange: &Exchange,
    error: &vrcr_shared::console::PlaybackError,
) {
    let report = || {
        inner.dependencies.stats.playback.playback_error(
            &exchange.path,
            error,
            &inner.dependencies.console,
        )
    };
    if let Some(attempt) = &exchange.retry_attempt {
        attempt.while_current(report);
    } else {
        report();
    }
}

async fn prepare_manifest(response: &mut UpstreamResponse, deadline: Duration) -> bool {
    if response.status == StatusCode::PARTIAL_CONTENT
        && let Some(length) = range::complete_length(&response.headers)
    {
        return range::prepare_manifest(response, length, deadline.min(Duration::from_secs(1)))
            .await;
    }
    response.status == StatusCode::OK
}

fn response_kind(
    exchange: &Exchange,
    content_type: Option<&str>,
    fallback: RelayKind,
) -> RelayKind {
    let media = content_type
        .and_then(|kind| kind.split(';').next())
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if manifest::is_likely_manifest("", "", Some(&media)) {
        RelayKind::Manifest
    } else if media.starts_with("video/") || media.starts_with("audio/") {
        RelayKind::Segment
    } else if manifest::is_likely_manifest(&exchange.path, &exchange.target, None) {
        RelayKind::Manifest
    } else {
        fallback
    }
}

async fn send_player_response(
    inner: &Inner,
    direct: Option<UpstreamRequest>,
    outbound: UpstreamRequest,
    playback: &str,
    exchange: &Exchange,
    request_kind: RelayKind,
    deadline: tokio::time::Instant,
) -> Result<(UpstreamResponse, bool), UpstreamError> {
    let conditional = (outbound.headers.contains_key(IF_NONE_MATCH)
        || outbound.headers.contains_key(IF_MODIFIED_SINCE))
    .then(|| {
        let conditional_headers = outbound.headers.clone();
        let mut request = outbound.clone();
        request.headers.remove(IF_NONE_MATCH);
        request.headers.remove(IF_MODIFIED_SINCE);
        (conditional_headers, request)
    });
    let response = send_preferring_direct(inner, direct, outbound, playback, deadline).await?;
    let Some((conditional_headers, unconditional)) =
        conditional.filter(|_| response.status == StatusCode::NOT_MODIFIED)
    else {
        return Ok((response, false));
    };
    if let Some(content_type) = headers::first_header(&response.headers, "content-type")
        && response_kind(exchange, Some(&content_type), request_kind) != RelayKind::Manifest
    {
        return Ok((response, false));
    }
    if inner.validators.unchanged(
        playback,
        &exchange.target,
        &conditional_headers,
        &response.headers,
    ) {
        return Ok((response, false));
    }
    let mut refreshed = super::resend::send(
        inner.dependencies.upstream.as_ref(),
        unconditional,
        deadline,
    )
    .await?;
    if refreshed.status == StatusCode::NOT_MODIFIED {
        return Err(UpstreamError::new(
            "invalid_revalidation",
            "upstream returned 304 without a revalidation condition",
        ));
    }
    let content_type = headers::first_header(&refreshed.headers, "content-type");
    if !refreshed.status.is_success() {
        return Ok((refreshed, false));
    }
    let transformed = response_kind(exchange, content_type.as_deref(), request_kind)
        == RelayKind::Manifest
        && if exchange.method == Method::HEAD {
            refreshed.status == StatusCode::OK
        } else {
            prepare_manifest(&mut refreshed, inner.manifest_deadline).await
        };
    if transformed {
        return Ok((refreshed, true));
    }
    Ok((response, false))
}

async fn send_preferring_direct(
    inner: &Inner,
    direct: Option<UpstreamRequest>,
    proxied: UpstreamRequest,
    playback: &str,
    deadline: tokio::time::Instant,
) -> Result<UpstreamResponse, UpstreamError> {
    if let Some(request) = direct {
        match tokio::time::timeout(
            DIRECT_HEADER_DEADLINE,
            inner.dependencies.upstream.send(request),
        )
        .await
        {
            Ok(Ok(response)) if response.status.is_success() => return Ok(response),
            _ => inner.slow.give_up(playback, &inner.dependencies.console),
        }
    }
    super::resend::send(inner.dependencies.upstream.as_ref(), proxied, deadline).await
}
