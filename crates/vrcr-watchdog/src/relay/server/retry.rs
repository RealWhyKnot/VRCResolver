use super::*;
use crate::relay::retry::{self, Answer, MAX_BODY, RECREATE};
use crate::stats::RelayKind;

pub(super) async fn inspect(mut response: UpstreamResponse) -> (UpstreamResponse, Option<Bytes>) {
    let mut buffered = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let complete = loop {
        match tokio::time::timeout_at(deadline, response.body.next()).await {
            Ok(Some(Ok(chunk))) => {
                if buffered.len().saturating_add(chunk.len()) > MAX_BODY {
                    response.body = Box::pin(
                        futures_util::stream::once(async { Ok(chunk) }).chain(response.body),
                    );
                    break false;
                }
                buffered.extend_from_slice(&chunk);
            }
            Ok(None) => break true,
            Ok(Some(Err(error))) => {
                response.body =
                    Box::pin(futures_util::stream::once(async { Err(error) }).chain(response.body));
                break false;
            }
            Err(_) => break false,
        }
    };
    let body = Bytes::from(buffered);
    let saved = (complete
        && content_length(&response.headers)
            .is_none_or(|length| length == u64::try_from(body.len()).unwrap_or(u64::MAX)))
    .then(|| body.clone());
    if !body.is_empty() {
        let prefix = body;
        response.body =
            Box::pin(futures_util::stream::once(async { Ok(prefix) }).chain(response.body));
    }
    (response, saved)
}

pub(super) fn response(answer: Answer) -> UpstreamResponse {
    UpstreamResponse {
        direct: false,
        final_url: None,
        status: answer.status,
        headers: answer.headers,
        body: Box::pin(futures_util::stream::once(async { Ok(answer.body) })),
    }
}

pub(super) fn terminal() -> UpstreamResponse {
    let body = Bytes::from_static(RECREATE.as_bytes());
    let mut headers = http::HeaderMap::new();
    headers.insert(CONTENT_LENGTH, HeaderValue::from(body.len()));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-vrcr-reason", HeaderValue::from_static(RECREATE));
    headers.insert("retry-after", HeaderValue::from_static("5"));
    response(Answer {
        status: StatusCode::GONE,
        headers,
        body,
        reason: RECREATE,
        until: std::time::SystemTime::UNIX_EPOCH,
    })
}

const MIN_SERVED_BYTES: u64 = 64 * 1024;
const MIN_SERVED_DURATION_MS: i64 = 5_000;

impl Inner {
    pub(super) fn connection_failure(&self, id: &str, started: Instant, reason: &str) {
        let now = Instant::now();
        let message = format!(
            "connection failed id={id} reason={reason} elapsed_ms={}",
            ms(started.elapsed())
        );
        let mut last = self
            .last_connection_warn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let warn = last.is_none_or(|at| now.duration_since(at) >= CONNECTION_FAILURE_WARN_INTERVAL);
        if warn {
            *last = Some(now);
        }
        drop(last);
        if warn {
            self.dependencies
                .console
                .log_warn(Component::Relay, &message);
        } else if self.verbose {
            self.dependencies
                .log
                .line(&format!("[relay][debug] {message}"));
        }
    }

    pub(super) fn report_retries(&self, force: bool) {
        if let Some(report) = &self.dependencies.recovery.report {
            for feedback in self
                .dependencies
                .stats
                .playback
                .retry_reports((self.dependencies.now)(), force)
            {
                report(feedback);
            }
        }
    }

    pub(super) fn retire(&self, exchange: &mut Exchange, playback: &str) {
        if self.retries.retire(playback, (self.dependencies.now)()) {
            exchange.recovery = true;
            if let Some(invalidate) = &self.dependencies.recovery.invalidate {
                if let Some(source) = self
                    .dependencies
                    .stats
                    .playback
                    .source_for_path(&exchange.path)
                {
                    invalidate(&source);
                }
                invalidate(&exchange.target);
            }
        }
        exchange.retry_reason = Some(retry::RECREATE.to_owned());
    }

    pub(super) fn route_succeeded(&self, sample: &TimingSample, kind: RelayKind, now: SystemTime) {
        if kind == RelayKind::Segment {
            remember_play(&self.served_plays, &play_key(sample), now);
        }
    }

    pub(super) fn route_delivered(
        &self,
        sample: &TimingSample,
        attempt: Option<&crate::relay::retry::RetryAttempt>,
        kind: RelayKind,
        now: SystemTime,
    ) {
        if kind == RelayKind::Segment
            && sample.method.eq_ignore_ascii_case("GET")
            && matches!(sample.player_status, 200 | 206)
            && !matches!(
                sample.failure.as_deref(),
                Some("client_disconnect" | "shutdown")
            )
            && sample.bytes_sent >= MIN_SERVED_BYTES
            && sample.total_ms >= MIN_SERVED_DURATION_MS
        {
            let mark = || {
                remember_play(&self.served_plays, &play_key(sample), now);
            };
            if let Some(attempt) = attempt {
                attempt.while_current(mark);
            } else {
                mark();
            }
        }
    }

    pub(super) fn route_failure(
        &self,
        sample: &TimingSample,
        kind: RelayKind,
        slow: bool,
    ) -> Option<String> {
        if sample.target_url.is_empty() {
            return None;
        }
        let play = play_key(sample);
        retry::terminal_failure(sample)
            .filter(|_| kind == RelayKind::Manifest || !has_play(&self.served_plays, &play))
            .or_else(|| slow.then(|| "slow_live".to_owned()))
    }

    pub(super) fn route_failed(&self, sample: &TimingSample, reason: String, now: SystemTime) {
        let Some(failed) = &self.dependencies.recovery.failed else {
            return;
        };
        if !remember_play(&self.failed_plays, &play_key(sample), now) {
            return;
        }
        failed(&retry::RouteFailure {
            source_url: self
                .dependencies
                .stats
                .playback
                .source_for_path(&sample.local_path),
            target_url: sample.target_url.clone(),
            reason,
        });
    }
}

fn play_key(sample: &TimingSample) -> String {
    crate::relay::activity::play_id(&sample.local_path)
        .unwrap_or(&sample.target_url)
        .to_owned()
}

fn has_play(plays: &Mutex<HashMap<String, SystemTime>>, play: &str) -> bool {
    plays
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(play)
}

fn remember_play(plays: &Mutex<HashMap<String, SystemTime>>, play: &str, now: SystemTime) -> bool {
    let mut plays = plays
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if plays.contains_key(play) {
        return false;
    }
    if plays.len() >= retry::MAX_FAILED_PLAYS
        && let Some(oldest) = plays
            .iter()
            .min_by_key(|(_, at)| **at)
            .map(|(key, _)| key.clone())
    {
        plays.remove(&oldest);
    }
    plays.insert(play.to_owned(), now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::upstream::{Sending, UpstreamError};

    struct NoopUpstream;

    impl Upstream for NoopUpstream {
        fn send(&self, _: UpstreamRequest) -> Sending<'_> {
            Box::pin(async { Err(UpstreamError::new("unused", "unused")) })
        }
    }

    fn inner() -> Inner {
        Inner {
            port: 0,
            scheme: "http".to_owned(),
            header_deadline: DEFAULT_TIMEOUT,
            idle_timeout: DEFAULT_TIMEOUT,
            downstream_timeout: DEFAULT_DOWNSTREAM_TIMEOUT,
            manifest_deadline: DEFAULT_TIMEOUT,
            verbose: false,
            tls: None,
            dependencies: RelayDependencies {
                recovery: crate::relay::retry::Hooks::default(),
                upstream: Arc::new(NoopUpstream),
                policy: Arc::new(RwLock::new(FirstPartyPolicy::default())),
                activity: Arc::new(RelayActivity::new()),
                hitch: Arc::new(HitchDetector::new()),
                stats: Arc::new(Stats::new(SystemTime::UNIX_EPOCH)),
                manifests: Arc::default(),
                now: crate::clock::system(),
                console: Console::new(
                    Box::new(io::sink()),
                    vrcr_shared::console::Style::plain(),
                    String::new,
                ),
                log: Log::disabled(),
            },
            targets: TargetResolver::new(),
            live_playlists: crate::relay::live::history::History::default(),
            validators: validators::MediaValidators::default(),
            retries: Arc::new(crate::relay::retry::RetryMemory::default()),
            slow: crate::relay::direct::SlowStreams::default(),
            startup_prefetch: Arc::new(crate::relay::prefetch::StartupPrefetch::default()),
            failed_plays: Mutex::new(HashMap::new()),
            served_plays: Mutex::new(HashMap::new()),
            last_connection_warn: Mutex::new(None),
            connections: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            in_flight: AtomicUsize::new(0),
            request_counter: AtomicU64::new(0),
            request_prefix: "test".to_owned(),
            shutdown: CancellationToken::new(),
            tasks: TaskTracker::new(),
        }
    }

    fn sample(play: &str, bytes_sent: u64, total_ms: i64, failure: Option<&str>) -> TimingSample {
        TimingSample {
            suppressed: false,
            recovery: false,
            retry_reason: None,
            request_id: "req-1".to_owned(),
            stream_id: String::new(),
            player_status: 200,
            playlist_shape: None,
            method: "GET".to_owned(),
            local_path: format!("/play/{play}/video.mp4"),
            target_url: "https://cdn.example/video.mp4".to_owned(),
            status: 200,
            header_ms: 10,
            total_ms,
            bytes_sent,
            media: None,
            lazy_state: None,
            lazy_wait_ms: -1,
            lazy_generator: None,
            failure: failure.map(str::to_owned),
            cf_ray: None,
        }
    }

    #[test]
    fn route_delivered_requires_currency_bytes_and_duration() {
        let now = SystemTime::UNIX_EPOCH;
        let state = inner();

        let fast_partial = sample("fast", 96 * 1024, 30, Some("upstream_body_error"));
        state.route_delivered(&fast_partial, None, RelayKind::Segment, now);
        assert!(!has_play(&state.served_plays, "fast"));
        assert_eq!(
            state.route_failure(&fast_partial, RelayKind::Segment, false),
            Some("upstream_body_error".to_owned())
        );

        let slow_tiny = sample("tiny", 1024, 6_000, Some("upstream_body_error"));
        state.route_delivered(&slow_tiny, None, RelayKind::Segment, now);
        assert!(!has_play(&state.served_plays, "tiny"));

        let disconnected = sample(
            "disc",
            MIN_SERVED_BYTES,
            MIN_SERVED_DURATION_MS,
            Some("client_disconnect"),
        );
        state.route_delivered(&disconnected, None, RelayKind::Segment, now);
        assert!(!has_play(&state.served_plays, "disc"));

        let stale = state.retries.begin("k1", "stale");
        let newer = state.retries.begin("k1", "stale");
        newer.succeeded(|| {});
        let stale_sample = sample(
            "stale",
            MIN_SERVED_BYTES,
            MIN_SERVED_DURATION_MS,
            Some("upstream_body_error"),
        );
        state.route_delivered(&stale_sample, Some(&stale), RelayKind::Segment, now);
        assert!(!has_play(&state.served_plays, "stale"));

        let current = state.retries.begin("k2", "sustained");
        let sustained = sample(
            "sustained",
            MIN_SERVED_BYTES,
            MIN_SERVED_DURATION_MS,
            Some("upstream_body_error"),
        );
        state.route_delivered(&sustained, Some(&current), RelayKind::Segment, now);
        assert!(has_play(&state.served_plays, "sustained"));
        assert_eq!(
            state.route_failure(&sustained, RelayKind::Segment, false),
            None
        );
    }
}
