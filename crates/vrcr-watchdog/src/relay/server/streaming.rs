use super::*;
use url::Url;

pub fn play_url(port: u16, scheme: &str, play_id: &str, file: &str, target: &str) -> String {
    format!(
        "{scheme}://127.0.0.1:{port}/play/{play_id}/{file}?target={}",
        targets::encode_target_parameter(target)
    )
}

pub(super) async fn accept_loop(inner: Arc<Inner>, listener: TcpListener) {
    loop {
        let accepted = tokio::select! {
            () = inner.shutdown.cancelled() => return,
            result = listener.accept() => result,
        };
        match accepted {
            Ok((stream, _)) => {
                let Ok(permit) = Arc::clone(&inner.connections).try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let connection = Arc::clone(&inner);
                inner.tasks.spawn(async move {
                    let _permit = permit;
                    serve_connection(connection, stream).await;
                });
            }
            Err(error) => {
                inner.connection_failure(
                    &inner.next_id("accept"),
                    Instant::now(),
                    &format!("accept_{:?}", error.kind()),
                );
                tokio::select! {
                    () = inner.shutdown.cancelled() => return,
                    () = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        }
    }
}

pub(super) fn respond_manifest(
    inner: &Arc<Inner>,
    exchange: Exchange,
    response: UpstreamResponse,
    policy: FirstPartyPolicy,
    content_type: Option<String>,
    guard: InFlight,
    abort: CancellationToken,
) -> Response<Body> {
    let copied = headers::copy_response_headers(&response.headers, true);
    let mut output = Response::new(Empty::new().map_err(never).boxed());
    *output.status_mut() = response.status;
    *output.headers_mut() = copied.headers;
    let resolved_content_type =
        content_type.unwrap_or_else(|| manifest::DEFAULT_CONTENT_TYPE.to_owned());
    if let Ok(header) = HeaderValue::from_str(&resolved_content_type) {
        output.headers_mut().insert(CONTENT_TYPE, header);
    }

    let (sender, body) = channel_body(&abort);
    *output.body_mut() = body;
    let task_inner = std::sync::Arc::clone(inner);
    inner.tasks.spawn(async move {
        let _guard = guard;
        pump_manifest(task_inner, exchange, response, policy, sender, abort).await;
    });
    output
}

pub(super) async fn pump_manifest(
    inner: Arc<Inner>,
    exchange: Exchange,
    response: UpstreamResponse,
    policy: FirstPartyPolicy,
    sender: mpsc::Sender<Bytes>,
    abort: CancellationToken,
) {
    let base = response
        .final_url
        .or_else(|| Url::parse(&exchange.target).ok());
    let stream_directly =
        content_length(&response.headers).is_some_and(|length| length <= 256 * 1024);
    let upstream = response.body;
    let mut sink = ChannelSink {
        sender,
        idle: inner.idle_timeout,
        written: 0,
    };
    let client = sink.sender.clone();
    let identity = super::super::live::history::identity(&exchange.target);
    let known_live = inner.live_playlists.contains(&identity, Instant::now());
    let parent_variables = hls::inherited_variables(&exchange.path);
    let binding = base
        .as_ref()
        .zip(super::super::activity::play_id(&exchange.path))
        .map(|(base, play)| manifest::Binding {
            base,
            play,
            player_query: &exchange.player_query,
            parent_variables: &parent_variables,
        });
    let work = manifest::localize_relay_stream_with_budget(
        &policy,
        upstream,
        &mut sink,
        manifest::MAX_MANIFEST_BYTES,
        Duration::from_secs(1).min(inner.manifest_deadline / 4),
        if known_live {
            manifest::Buffering::Live
        } else if stream_directly {
            manifest::Buffering::Small
        } else {
            manifest::Buffering::Unknown
        },
        binding,
    );
    let outcome = tokio::select! {
        () = inner.shutdown.cancelled() => None,
        () = client.closed() => Some(Ok(Err(io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected")))),
        result = tokio::time::timeout(inner.manifest_deadline, work) => Some(result),
    };
    let mut media = None;
    let mut shape = None;
    let (bytes_sent, failure): (u64, Option<String>) = match outcome {
        None => (sink.written, Some("shutdown".to_owned())),
        Some(Err(_)) => (sink.written, Some("upstream_timeout".to_owned())),
        Some(Ok(Err(error))) => (sink.written, Some(sink_failure(&error))),
        Some(Ok(Ok(result))) => {
            media = result.media;
            shape = Some(result.shape());
            if !result.exceeded {
                inner
                    .live_playlists
                    .observe(identity, result.media, Instant::now());
            }

            (
                result.bytes_out,
                result.exceeded.then(|| "manifest_size_limit".to_owned()),
            )
        }
    };
    inner.dependencies.stats.record_relay_bytes(
        exchange.upstream_class,
        bytes_sent,
        (inner.dependencies.now)(),
    );
    let mut sample = exchange.sample(bytes_sent, failure.as_deref());
    sample.media = media;
    sample.playlist_shape = shape;
    inner.record_exchange(&exchange, &sample);
    if failure
        .as_deref()
        .is_some_and(|reason| reason != "manifest_size_limit")
    {
        abort.cancel();
    }
}

pub(super) fn sink_failure(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::TimedOut => "body_write_timeout",
        io::ErrorKind::BrokenPipe => "client_disconnect",
        _ => "upstream_body_error",
    }
    .to_owned()
}

pub(super) fn respond_stream(
    inner: &Arc<Inner>,
    exchange: Exchange,
    response: UpstreamResponse,
    content_type: Option<String>,
    has_body: bool,
    guard: InFlight,
    abort: CancellationToken,
) -> Response<Body> {
    let manifest_head = exchange.method == Method::HEAD
        && response.status == StatusCode::OK
        && exchange.response_kind == Some(crate::stats::RelayKind::Manifest);
    let copied = headers::copy_response_headers(&response.headers, manifest_head);
    let declared = (!manifest_head)
        .then(|| content_length(&response.headers))
        .flatten();
    let expected = if response.status == StatusCode::PARTIAL_CONTENT {
        super::range::body_length(&response.headers).or(declared)
    } else {
        declared
    };
    let mut output = Response::new(Empty::new().map_err(never).boxed());
    *output.status_mut() = response.status;
    *output.headers_mut() = copied.headers;
    if exchange.retry_reason.as_deref() == Some(crate::relay::retry::RECREATE) {
        output
            .headers_mut()
            .insert(http::header::CONNECTION, HeaderValue::from_static("close"));
    }
    if let Some(header) = content_type
        .filter(|text| !text.trim().is_empty())
        .and_then(|text| HeaderValue::from_str(&text).ok())
    {
        output.headers_mut().insert(CONTENT_TYPE, header);
    }
    if let Some(len) = declared {
        output
            .headers_mut()
            .insert(CONTENT_LENGTH, HeaderValue::from(len));
    }

    if !has_body || declared == Some(0) {
        inner.record_exchange(&exchange, &exchange.sample(0, None));
        drop(guard);
        return output;
    }
    let body_abort = abort.child_token();
    let (sender, body) = channel_body(&body_abort);
    *output.body_mut() = body;
    let task_inner = std::sync::Arc::clone(inner);
    inner.tasks.spawn(async move {
        let _guard = guard;
        let length = BodyLength { declared, expected };
        pump_body(
            task_inner,
            exchange,
            response.body,
            length,
            sender,
            body_abort,
            abort,
        )
        .await;
    });
    output
}

struct BodyLength {
    declared: Option<u64>,
    expected: Option<u64>,
}

const STREAM_CHANNEL_CAPACITY: usize = 16;
const BYTE_FLUSH_THRESHOLD: u64 = 64 * 1024;
const BYTE_FLUSH_INTERVAL: Duration = Duration::from_millis(200);

async fn pump_body(
    inner: Arc<Inner>,
    exchange: Exchange,
    mut upstream: BodyStream,
    length: BodyLength,
    sender: mpsc::Sender<Bytes>,
    body_abort: CancellationToken,
    abort: CancellationToken,
) {
    let mut bytes_sent: u64 = 0;
    let mut pending_bytes: u64 = 0;
    let mut last_flush = Instant::now();
    let mut failure: Option<String> = None;
    let mut stopped = false;
    let idle_sleep = tokio::time::sleep(inner.idle_timeout);
    let write_sleep = tokio::time::sleep(inner.downstream_timeout);
    tokio::pin!(idle_sleep, write_sleep);
    loop {
        idle_sleep
            .as_mut()
            .reset(tokio::time::Instant::now() + inner.idle_timeout);
        let chunk = tokio::select! {
            biased;
            () = inner.shutdown.cancelled() => { stopped = true; break; }
            () = sender.closed() => { failure = Some("client_disconnect".to_owned()); break; }
            () = &mut idle_sleep => { failure = Some("body_idle_timeout".to_owned()); break; }
            result = upstream.next() => match result {
                None => break,
                Some(Err(_)) => {
                    failure = Some("upstream_body_error".to_owned());
                    break;
                }
                Some(Ok(bytes)) => bytes,
            },
        };
        let count = u64::try_from(chunk.len()).expect("length fits the byte counter");
        if length
            .expected
            .is_some_and(|expected| bytes_sent.saturating_add(count) > expected)
        {
            failure = Some("upstream_body_error".to_owned());
            break;
        }
        match sender.try_send(chunk) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Closed(_)) => {
                failure = Some("client_disconnect".to_owned());
                break;
            }
            Err(mpsc::error::TrySendError::Full(chunk)) => {
                write_sleep
                    .as_mut()
                    .reset(tokio::time::Instant::now() + inner.downstream_timeout);
                let sent = tokio::select! {
                    () = inner.shutdown.cancelled() => { stopped = true; break; }
                    () = &mut write_sleep => {
                        failure = Some("body_write_timeout".to_owned());
                        break;
                    }
                    result = sender.send(chunk) => result,
                };
                if sent.is_err() {
                    failure = Some("client_disconnect".to_owned());
                    break;
                }
            }
        }
        bytes_sent += count;
        pending_bytes += count;
        if pending_bytes >= BYTE_FLUSH_THRESHOLD || last_flush.elapsed() >= BYTE_FLUSH_INTERVAL {
            inner.dependencies.stats.record_relay_bytes(
                exchange.upstream_class,
                pending_bytes,
                (inner.dependencies.now)(),
            );
            pending_bytes = 0;
            last_flush = Instant::now();
        }
        if length.declared == length.expected && length.declared == Some(bytes_sent) {
            break;
        }
    }
    if pending_bytes > 0 {
        inner.dependencies.stats.record_relay_bytes(
            exchange.upstream_class,
            pending_bytes,
            (inner.dependencies.now)(),
        );
    }
    if failure.is_none()
        && !stopped
        && let Some(len) = length.expected
        && bytes_sent < len
    {
        failure = Some("upstream_short_body".to_owned());
    }

    if stopped && failure.is_none() {
        failure = Some("shutdown".to_owned());
    }
    inner.record_exchange(&exchange, &exchange.sample(bytes_sent, failure.as_deref()));
    drop(upstream);
    if failure.is_some() || stopped {
        body_abort.cancel();
        if stopped
            || matches!(
                failure.as_deref(),
                Some("body_write_timeout" | "client_disconnect")
            )
        {
            abort.cancel();
        }
    }
}

pub(super) fn channel_body(abort: &CancellationToken) -> (mpsc::Sender<Bytes>, Body) {
    let (sender, mut receiver) = mpsc::channel::<Bytes>(STREAM_CHANNEL_CAPACITY);
    let abort = abort.clone();
    let stream = futures_util::stream::poll_fn(move |cx| match receiver.poll_recv(cx) {
        Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok::<_, io::Error>(Frame::data(bytes)))),
        Poll::Ready(None) if abort.is_cancelled() => Poll::Ready(Some(Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "relay aborted the response",
        )))),
        Poll::Ready(None) => Poll::Ready(None),
        Poll::Pending => Poll::Pending,
    });
    (sender, BodyExt::boxed(StreamBody::new(stream)))
}
