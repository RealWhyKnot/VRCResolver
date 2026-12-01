use super::*;
use url::Url;

pub(super) fn respond_manifest(
    inner: &Arc<Inner>,
    ex: Exchange,
    resp: UpstreamResponse,
    policy: FirstPartyPolicy,
    content_type: Option<String>,
    guard: InFlight,
    abort: CancellationToken,
) -> Response<Body> {
    let copied = headers::copy_response_headers(&resp.headers, true);
    let mut out = Response::new(Empty::new().map_err(never).boxed());
    *out.status_mut() = resp.status;
    *out.headers_mut() = copied.headers;
    let ct = content_type.unwrap_or_else(|| manifest::DEFAULT_CONTENT_TYPE.to_owned());
    if let Ok(header) = HeaderValue::from_str(&ct) {
        out.headers_mut().insert(CONTENT_TYPE, header);
    }

    let (tx, body) = channel_body(&abort);
    *out.body_mut() = body;
    let task_inner = std::sync::Arc::clone(inner);
    inner.tasks.spawn(async move {
        let _guard = guard;
        pump_manifest(task_inner, ex, resp, policy, tx, abort).await;
    });
    out
}

pub(super) async fn pump_manifest(
    inner: Arc<Inner>,
    ex: Exchange,
    response: UpstreamResponse,
    policy: FirstPartyPolicy,
    tx: mpsc::Sender<Bytes>,
    abort: CancellationToken,
) {
    let base = response.final_url.or_else(|| Url::parse(&ex.target).ok());
    let stream_directly =
        content_length(&response.headers).is_some_and(|length| length <= 256 * 1024);
    let upstream = response.body;
    let mut sink = ChannelSink {
        tx,
        idle: inner.idle_timeout,
        written: 0,
    };
    let client = sink.tx.clone();
    let identity = super::super::live::history::identity(&ex.target);
    let known_live = inner.live_playlists.contains(&identity, Instant::now());
    let parent_variables = hls::inherited_variables(&ex.path);
    let binding = base
        .as_ref()
        .zip(super::super::activity::play_id(&ex.path))
        .map(|(base, play)| manifest::Binding {
            base,
            play,
            player_query: &ex.player_query,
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
    let (bytes_out, failure): (u64, Option<String>) = match outcome {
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
    inner
        .deps
        .stats
        .record_relay_bytes(ex.upstream_class, bytes_out, (inner.deps.now)());
    let mut sample = ex.sample(bytes_out, failure.as_deref());
    sample.media = media;
    sample.playlist_shape = shape;
    inner.record_exchange(&ex, &sample);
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
    ex: Exchange,
    resp: UpstreamResponse,
    content_type: Option<String>,
    has_body: bool,
    guard: InFlight,
    abort: CancellationToken,
) -> Response<Body> {
    let manifest_head = ex.method == Method::HEAD
        && resp.status == StatusCode::OK
        && ex.response_kind == Some(crate::stats::RelayKind::Manifest);
    let copied = headers::copy_response_headers(&resp.headers, manifest_head);
    let declared = (!manifest_head)
        .then(|| content_length(&resp.headers))
        .flatten();
    let expected = if resp.status == StatusCode::PARTIAL_CONTENT {
        super::range::body_length(&resp.headers).or(declared)
    } else {
        declared
    };
    let mut out = Response::new(Empty::new().map_err(never).boxed());
    *out.status_mut() = resp.status;
    *out.headers_mut() = copied.headers;
    if ex.retry_reason.as_deref() == Some(crate::relay::retry::RECREATE) {
        out.headers_mut()
            .insert(http::header::CONNECTION, HeaderValue::from_static("close"));
    }
    if let Some(header) = content_type
        .filter(|text| !text.trim().is_empty())
        .and_then(|text| HeaderValue::from_str(&text).ok())
    {
        out.headers_mut().insert(CONTENT_TYPE, header);
    }
    if let Some(len) = declared {
        out.headers_mut()
            .insert(CONTENT_LENGTH, HeaderValue::from(len));
    }

    if !has_body || declared == Some(0) {
        inner.record_exchange(&ex, &ex.sample(0, None));
        drop(guard);
        return out;
    }
    let (tx, body) = channel_body(&abort);
    *out.body_mut() = body;
    let task_inner = std::sync::Arc::clone(inner);
    inner.tasks.spawn(async move {
        let _guard = guard;
        let length = BodyLength { declared, expected };
        pump_body(task_inner, ex, resp.body, length, tx, abort).await;
    });
    out
}

struct BodyLength {
    declared: Option<u64>,
    expected: Option<u64>,
}

async fn pump_body(
    inner: Arc<Inner>,
    ex: Exchange,
    mut upstream: BodyStream,
    length: BodyLength,
    tx: mpsc::Sender<Bytes>,
    abort: CancellationToken,
) {
    let mut bytes_out: u64 = 0;
    let mut failure: Option<String> = None;
    let mut stopped = false;
    loop {
        let read = tokio::select! {
            biased;
            () = inner.shutdown.cancelled() => { stopped = true; break; }
            () = tx.closed() => { failure = Some("client_disconnect".to_owned()); break; }
            result = tokio::time::timeout(inner.idle_timeout, upstream.next()) => result,
        };
        let chunk = match read {
            Err(_) => {
                failure = Some("body_idle_timeout".to_owned());
                break;
            }
            Ok(None) => break,
            Ok(Some(Err(_))) => {
                failure = Some("upstream_body_error".to_owned());
                break;
            }
            Ok(Some(Ok(bytes))) => bytes,
        };
        let count = u64::try_from(chunk.len()).expect("length fits the byte counter");
        if length
            .expected
            .is_some_and(|expected| bytes_out.saturating_add(count) > expected)
        {
            failure = Some("upstream_body_error".to_owned());
            break;
        }
        let sent = tokio::select! {
            () = inner.shutdown.cancelled() => { stopped = true; break; }
            result = tokio::time::timeout(inner.idle_timeout, tx.send(chunk)) => result,
        };
        match sent {
            Err(_) => {
                failure = Some("body_write_timeout".to_owned());
                break;
            }
            Ok(Err(_)) => {
                failure = Some("client_disconnect".to_owned());
                break;
            }
            Ok(Ok(())) => {
                bytes_out += count;
                inner
                    .deps
                    .stats
                    .record_relay_bytes(ex.upstream_class, count, (inner.deps.now)());
                if length.declared == length.expected && length.declared == Some(bytes_out) {
                    break;
                }
            }
        }
    }
    if failure.is_none()
        && !stopped
        && let Some(len) = length.expected
        && bytes_out < len
    {
        failure = Some("upstream_short_body".to_owned());
    }

    if stopped && failure.is_none() {
        failure = Some("shutdown".to_owned());
    }
    inner.record_exchange(&ex, &ex.sample(bytes_out, failure.as_deref()));
    drop(upstream);
    if failure.is_some() || stopped {
        abort.cancel();
    }
}

pub(super) fn channel_body(abort: &CancellationToken) -> (mpsc::Sender<Bytes>, Body) {
    let (tx, mut rx) = mpsc::channel::<Bytes>(1);
    let abort = abort.clone();
    let stream = futures_util::stream::poll_fn(move |cx| match rx.poll_recv(cx) {
        Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok::<_, io::Error>(Frame::data(bytes)))),
        Poll::Ready(None) if abort.is_cancelled() => Poll::Ready(Some(Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "relay aborted the response",
        )))),
        Poll::Ready(None) => Poll::Ready(None),
        Poll::Pending => Poll::Pending,
    });
    (tx, BodyExt::boxed(StreamBody::new(stream)))
}
