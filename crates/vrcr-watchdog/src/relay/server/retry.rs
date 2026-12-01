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

impl Inner {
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
