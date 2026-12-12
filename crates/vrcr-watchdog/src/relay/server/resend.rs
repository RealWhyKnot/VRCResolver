use super::*;
use crate::relay::upstream::UpstreamError;

const BACKOFFS: [Duration; 2] = [Duration::from_millis(150), Duration::from_millis(350)];
const TRANSIENT_ERRORS: [&str; 3] = ["connect_error", "request_error", "timeout"];
const DIRECT_HEADER_DEADLINE: Duration = Duration::from_secs(3);

pub(super) async fn send_preferring_direct(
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
    send(inner.dependencies.upstream.as_ref(), proxied, deadline).await
}

pub(super) async fn send(
    upstream: &dyn Upstream,
    request: UpstreamRequest,
    deadline: tokio::time::Instant,
) -> Result<UpstreamResponse, UpstreamError> {
    let idempotent = request.method == Method::GET || request.method == Method::HEAD;
    let mut backoffs = BACKOFFS.iter();
    loop {
        let sent = match tokio::time::timeout_at(deadline, upstream.send(request.clone())).await {
            Ok(result) => result,
            Err(_) => {
                return Err(UpstreamError::new(
                    "upstream_timeout",
                    "upstream request exceeded deadline",
                ));
            }
        };
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Some(backoff) = backoffs
            .next()
            .filter(|backoff| idempotent && is_transient(&sent) && remaining > **backoff)
        else {
            return sent;
        };
        drop(sent);
        tokio::time::sleep(*backoff).await;
    }
}

fn is_transient(sent: &Result<UpstreamResponse, UpstreamError>) -> bool {
    matches!(sent, Err(error) if TRANSIENT_ERRORS.contains(&error.kind))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use http::HeaderMap;
    use url::Url;

    use super::*;
    use crate::relay::upstream::Sending;

    enum Outcome {
        Status(StatusCode),
        Error(&'static str),
        Hang,
    }

    struct ScriptedUpstream {
        outcomes: Mutex<VecDeque<Outcome>>,
        attempts: AtomicUsize,
    }

    impl ScriptedUpstream {
        fn new(outcomes: Vec<Outcome>) -> Self {
            Self {
                outcomes: Mutex::new(outcomes.into()),
                attempts: AtomicUsize::new(0),
            }
        }
    }

    impl Upstream for ScriptedUpstream {
        fn send(&self, _: UpstreamRequest) -> Sending<'_> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            let next = self
                .outcomes
                .lock()
                .expect("outcomes")
                .pop_front()
                .expect("scripted outcome");
            Box::pin(async move {
                match next {
                    Outcome::Status(status) => Ok(UpstreamResponse {
                        direct: true,
                        final_url: None,
                        status,
                        headers: HeaderMap::new(),
                        body: Box::pin(futures_util::stream::once(async {
                            Ok(Bytes::from_static(b"ok"))
                        })),
                    }),
                    Outcome::Error(kind) => Err(UpstreamError::new(kind, "transient")),
                    Outcome::Hang => std::future::pending().await,
                }
            })
        }
    }

    fn request(method: Method) -> UpstreamRequest {
        UpstreamRequest {
            method,
            url: Url::parse("https://cdn.example.test/video.mp4").expect("url"),
            headers: HeaderMap::new(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retries_transient_transport_errors_for_idempotent_methods() {
        for kind in ["connect_error", "request_error", "timeout"] {
            for method in [Method::GET, Method::HEAD] {
                let upstream = ScriptedUpstream::new(vec![
                    Outcome::Error(kind),
                    Outcome::Status(StatusCode::OK),
                ]);
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                let response = send(&upstream, request(method), deadline)
                    .await
                    .expect("second attempt should succeed");
                assert_eq!(response.status, StatusCode::OK);
                assert_eq!(upstream.attempts.load(Ordering::SeqCst), 2);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn never_retries_http_responses_or_non_idempotent_methods() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        for status in [
            StatusCode::NOT_FOUND,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            let upstream = ScriptedUpstream::new(vec![
                Outcome::Status(status),
                Outcome::Status(StatusCode::OK),
            ]);
            let response = send(&upstream, request(Method::GET), deadline)
                .await
                .expect("HTTP response");
            assert_eq!(response.status, status);
            assert_eq!(upstream.attempts.load(Ordering::SeqCst), 1);
        }

        let post_upstream = ScriptedUpstream::new(vec![
            Outcome::Error("connect_error"),
            Outcome::Status(StatusCode::OK),
        ]);
        let error = match send(&post_upstream, request(Method::POST), deadline).await {
            Ok(_) => panic!("POST must not retry"),
            Err(error) => error,
        };
        assert_eq!(error.kind, "connect_error");
        assert_eq!(post_upstream.attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn caps_retry_attempt_to_remaining_deadline() {
        let upstream = ScriptedUpstream::new(vec![Outcome::Error("connect_error"), Outcome::Hang]);
        let started = tokio::time::Instant::now();
        let deadline = started + Duration::from_millis(500);
        let error = match send(&upstream, request(Method::GET), deadline).await {
            Ok(_) => panic!("hanging retry must time out at deadline"),
            Err(error) => error,
        };
        assert_eq!(error.kind, "upstream_timeout");
        assert_eq!(upstream.attempts.load(Ordering::SeqCst), 2);
        assert_eq!(tokio::time::Instant::now(), deadline);
    }
}
