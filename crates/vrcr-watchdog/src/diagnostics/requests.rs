use super::*;

impl PlaybackLog {
    pub(crate) fn gateway_delivered(&self, id: &str, caller_id: &str, correlation: Option<&str>) {
        let session = vrcr_shared::trust_gateway::session_id(caller_id);
        if !session.is_empty()
            && let Some(play) = self.lock().get_mut(&play_key(id))
        {
            let alias = format!("play-{session}");
            play.alias(alias.clone());
            play.gateway_session = Some(alias);
            play.correlation_id = correlation.map(str::to_owned);
        }
    }

    pub fn trusts_origin(&self, path: &str, target: &str) -> bool {
        let Some(id) = crate::relay::activity::play_id(path) else {
            return false;
        };
        let Ok(url) = Url::parse(target) else {
            return false;
        };
        let alias = format!("play-{}", token(id));
        self.lock()
            .values()
            .filter(|play| play.aliases.contains(&alias))
            .max_by_key(|play| play.relay_priority(&alias))
            .is_some_and(|play| {
                play.resolver_origin.as_deref() == Some(url.origin().ascii_serialization().as_str())
            })
    }

    pub fn source_for_path(&self, path: &str) -> Option<String> {
        let alias = format!("play-{}", token(crate::relay::activity::play_id(path)?));
        self.lock()
            .values()
            .filter(|play| play.aliases.contains(&alias))
            .max_by_key(|play| play.relay_priority(&alias))
            .map(|play| play.source_url.clone())
    }

    pub fn playback_error(&self, path: &str, error: &PlaybackError, console: &Console) {
        let Some(playback) = crate::relay::activity::play_id(path) else {
            return;
        };
        let alias = format!("play-{}", token(playback));
        let mut plays = self.lock();
        let Some(play) = plays
            .values_mut()
            .filter(|play| play.aliases.contains(&alias))
            .max_by_key(|play| play.relay_priority(&alias))
        else {
            return;
        };
        let host = (error.message().is_some()
            && play
                .console_errors
                .insert((playback.to_owned(), error.clone())))
        .then(|| play.host.clone());
        drop(plays);
        if let Some(host) = host {
            console.playback_error(&host, error);
        }
    }

    pub fn begin_request(
        &self,
        path: &str,
        target: &str,
        request_id: &str,
        now: SystemTime,
        console: &Console,
    ) {
        let playback = crate::relay::activity::play_id(path)
            .map(token)
            .unwrap_or_else(|| "unknown".to_owned());
        let alias = format!("play-{playback}");
        let mut plays = self.lock();
        let key = plays
            .iter()
            .filter(|(_, play)| play.aliases.contains(&alias))
            .max_by_key(|(_, play)| play.relay_priority(&alias))
            .map(|(key, _)| key.clone())
            .or_else(|| {
                let target_key = url_key(target);
                plays
                    .iter()
                    .filter(|(_, play)| play.aliases.contains(&target_key))
                    .max_by_key(|(_, play)| play.relay_priority(&alias))
                    .map(|(key, _)| key.clone())
            })
            .unwrap_or_else(|| playback.clone());
        let lines = if plays.contains_key(&key) {
            Vec::new()
        } else {
            Self::make_room(&mut plays, now)
        };
        let play = plays
            .entry(key.clone())
            .or_insert_with(|| Play::new(key, target, now));
        play.alias(alias);
        play.seen = now;
        play.active.insert(request_id.to_owned());
        play.context.relay_contacted = true;
        play.refresh_relay();
        drop(plays);
        emit(console, lines);
    }

    pub fn request(
        &self,
        sample: &TimingSample,
        reasons: &str,
        now: SystemTime,
        console: &Console,
    ) {
        let playback = crate::relay::activity::play_id(&sample.local_path)
            .map(token)
            .unwrap_or_else(|| "unknown".to_owned());
        let alias = format!("play-{playback}");
        let mut target_key: Option<String> = None;
        let mut plays = self.lock();
        let key = plays
            .iter()
            .filter(|(_, play)| play.aliases.contains(&alias))
            .max_by_key(|(_, play)| play.relay_priority(&alias))
            .map(|(key, _)| key.clone())
            .or_else(|| {
                let target = target_key.get_or_insert_with(|| url_key(&sample.target_url));
                plays
                    .iter()
                    .filter(|(_, play)| play.aliases.contains(target.as_str()))
                    .max_by_key(|(_, play)| play.relay_priority(&alias))
                    .map(|(key, _)| key.clone())
            })
            .unwrap_or_else(|| playback.clone());
        let mut lines = if plays.contains_key(&key) {
            Vec::new()
        } else {
            Self::make_room(&mut plays, now)
        };
        let play = plays
            .entry(key.clone())
            .or_insert_with(|| Play::new(key.clone(), &sample.target_url, now));
        play.alias(alias);
        play.seen = now;
        play.active.remove(&sample.request_id);
        if matches!(sample.status, 200 | 206) && sample.failure.is_none() && !sample.suppressed {
            play.console_errors
                .retain(|(stream, _)| *stream != playback);
        }
        if sample.suppressed {
            play.context.suppressed_requests += 1;
        }
        if sample.recovery {
            play.context.recovery_attempts += 1;
            play.context.recovery_result = "clean_failure".to_owned();
        }
        if let Some(reason) = &sample.retry_reason {
            play.context.retry_reason = token(reason);
        }
        let segment_retry = reasons.split(',').any(|reason| reason == "segment-retry");
        if segment_retry {
            play.retries += 1;
        }
        play.bytes = play.bytes.saturating_add(sample.bytes_sent);
        let kind = match relay_kind(sample) {
            RelayKind::Manifest => {
                play.manifests += 1;
                play.manifest_max = play.manifest_max.max(sample.total_ms);
                "manifest"
            }
            RelayKind::Segment => {
                play.segments += 1;
                play.segment_max = play.segment_max.max(sample.total_ms);
                "segment"
            }
            RelayKind::Other => {
                play.other += 1;
                "other"
            }
        };
        for reason in reasons.split(',').filter(|reason| !reason.is_empty()) {
            count(&mut play.reasons, token(reason));
        }
        if !matches!(sample.status, 200 | 206) {
            count(&mut play.statuses, sample.status.to_string());
        }
        play.context.request_id.clone_from(&sample.request_id);
        if !sample.stream_id.is_empty() {
            play.context.stream_id = token(&sample.stream_id);
        }
        play.context.upstream_status = sample.status;
        play.context.player_status = sample.player_status;
        play.context.relay_contacted = true;
        play.context.relay_failure = sample.failure.as_deref().map(token);
        play.context.source = if sample.status >= 400 {
            "server"
        } else if let Some(reason) = sample.failure.as_deref() {
            if reason.starts_with("client") || reason.starts_with("body_write") {
                "client"
            } else {
                "network"
            }
        } else {
            "unknown"
        }
        .to_owned();
        play.refresh_relay();
        if let Some(shape) = &sample.playlist_shape {
            let identity = crate::relay::live::history::identity(&sample.target_url);
            if play.playlists.len() < 16 && play.playlists.insert(identity) {
                lines.push(format!(
                    "playlist req={} playback={} stream={} host={} {shape}",
                    sample.request_id,
                    play.id,
                    play.context.stream_id,
                    host(&sample.target_url)
                ));
            }
        }
        if sample.status >= 300 || sample.failure.is_some() {
            let reason = token(sample.failure.as_deref().unwrap_or("upstream_status"));
            let key = format!("{kind}-{}-{reason}", sample.status);
            if play.failures.len() >= 64
                && !play.failures.contains_key(&key)
                && let Some(oldest) = play
                    .failures
                    .iter()
                    .min_by_key(|(_, repeat)| repeat.at)
                    .map(|(key, _)| key.clone())
                && let Some(repeat) = play.failures.remove(&oldest)
                && repeat.reported != repeat.count
            {
                lines.push(format!(
                    "{} count={} suppressed={}",
                    repeat.line, repeat.count, play.context.suppressed_requests
                ));
            }
            {
                let target = target_key.unwrap_or_else(|| url_key(&sample.target_url));
                let retry = segment_retry
                    || play
                        .failures
                        .get(&key)
                        .is_some_and(|repeat| repeat.target == target);
                if retry && !segment_retry {
                    play.retries += 1;
                }
                let line = format!(
                    "request failed req={} playback={} stream={} kind={kind} host={} status={} elapsed_ms={} bytes={} retry={} sent={} reason={reason} hitches={} body={}{}",
                    sample.request_id,
                    play.id,
                    play.context.stream_id,
                    host(&sample.target_url),
                    sample.status,
                    sample.total_ms,
                    sample.bytes_sent,
                    retry,
                    sample.player_status,
                    if reasons.is_empty() { "none" } else { reasons },
                    if sample.player_status == 0 {
                        "unknown"
                    } else if sample.status == 0 {
                        "empty"
                    } else if sample.failure.as_deref() == Some("manifest_size_limit") {
                        "truncated"
                    } else if sample.failure.is_some() {
                        "aborted"
                    } else {
                        "complete"
                    },
                    crate::relay::hitch::cf_ray_part(sample.cf_ray.as_deref()),
                );
                let repeat = play.failures.entry(key).or_insert_with(|| Repeat {
                    count: 0,
                    reported: 0,
                    at: now,
                    line: String::new(),
                    target: target.clone(),
                });
                repeat.target.clone_from(&target);
                repeat.count += 1;
                repeat.line = if let Some(reason) = &sample.retry_reason {
                    format!(
                        "{line} retry_reason={} recovery={}",
                        token(reason),
                        if sample.recovery {
                            "clean_failure"
                        } else {
                            "none"
                        }
                    )
                } else {
                    line
                };
                if repeat.reported == 0
                    || now
                        .duration_since(repeat.at)
                        .is_ok_and(|duration| duration >= REPEAT)
                {
                    repeat.at = now;
                    repeat.reported = repeat.count;
                    lines.push(format!(
                        "{} count={} suppressed={}",
                        repeat.line, repeat.count, play.context.suppressed_requests
                    ));
                }
            }
        }
        let ending = (play.active.is_empty())
            .then(|| play.end_reason.clone())
            .flatten();
        if let Some(reason) = ending
            && let Some(play) = plays.remove(&key)
        {
            lines.extend(play.close(&reason, now));
        }
        drop(plays);
        emit(console, lines);
    }
}
