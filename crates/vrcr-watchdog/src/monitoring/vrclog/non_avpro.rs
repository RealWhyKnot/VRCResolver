use super::*;
use vrcr_shared::wire::Player;

const AVPRO_SOURCE_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_AVPRO_SOURCES: usize = 64;
pub(super) const GENERIC_PLAYER_ERROR: &str = "world_player_error";
pub(super) const GENERIC_VIDEO_ERROR: &str = "video_playback_error";

static VIDEO_URL_SCHEME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:https?|rtsp|rtsps|rtspt|rtmp|rtmps)://")
        .unwrap_or_else(|error| panic!("{error}"))
});

pub(super) fn player_error_url(line: &str) -> Option<(&str, url::Url)> {
    line.split_whitespace().find_map(|token| {
        let scheme = VIDEO_URL_SCHEME.find(token)?;
        let (prefix, candidate) = token.split_at(scheme.start());
        let url = prefix
            .chars()
            .next_back()
            .filter(|quote| matches!(quote, '\'' | '"'))
            .and_then(|quote| candidate.split_once(quote))
            .map_or_else(|| unquoted_url(candidate), |(quoted, _)| quoted);
        url::Url::parse(url).ok().map(|parsed| (url, parsed))
    })
}

fn unquoted_url(candidate: &str) -> &str {
    let mut parentheses = 0;
    let mut brackets = 0;
    let mut end = candidate.len();
    for (index, character) in candidate.char_indices() {
        match character {
            '(' => parentheses += 1,
            '[' => brackets += 1,
            ')' if parentheses > 0 => parentheses -= 1,
            ']' if brackets > 0 => brackets -= 1,
            ')' | ']' | '<' | '>' => {
                end = index;
                break;
            }
            _ => {}
        }
    }
    candidate[..end].trim_end_matches(['\'', '"', ',', '.', ';'])
}

fn gateway_session(raw: &str) -> Option<(String, u16)> {
    let url = url::Url::parse(raw).ok()?;
    if !url.host_str().is_some_and(is_local_gateway_host) {
        return None;
    }
    Some((
        crate::relay::activity::play_id(url.path())?.to_owned(),
        url.port_or_known_default()?,
    ))
}

impl VrcLogMonitor {
    pub(super) fn opened_matches(&self, opened: &str, line_url: &str) -> bool {
        if let (Some(opened), Some(observed)) = (gateway_session(opened), gateway_session(line_url))
            && opened != observed
        {
            return false;
        }
        let canonical = self.canonical(opened);
        let observed = self.canonical(line_url);
        if source_url::same_source(&observed, &canonical) {
            return true;
        }
        if self.is_attributed(&observed)
            || self
                .source_of(line_url)
                .is_some_and(|source| !source_url::same_source(&source, &observed))
        {
            return false;
        }
        source_url::same_source(line_url, opened)
            || source_url::same_source(line_url, &canonical)
            || self
                .origin(opened)
                .is_some_and(|origin| source_url::same_source(line_url, &origin.source_url))
            || self
                .relay_source(opened)
                .is_some_and(|source| source_url::same_source(line_url, &source))
    }

    pub(super) fn matches_open_video(&self, line_url: &str) -> bool {
        if gateway_session(line_url).is_some()
            && let Some(opened) = self
                .last_opening
                .as_ref()
                .map(|(url, _)| url.as_str())
                .or_else(|| self.stall.as_ref().map(|stall| stall.url.as_str()))
            && gateway_session(opened).is_some()
        {
            return self.opened_matches(opened, line_url);
        }
        [
            self.last_opening.as_ref().map(|(url, _)| url.as_str()),
            self.stall.as_ref().map(|stall| stall.url.as_str()),
            self.active.as_ref().map(|(url, _)| url.as_str()),
        ]
        .into_iter()
        .flatten()
        .any(|opened| self.opened_matches(opened, line_url))
    }

    pub(super) fn remember_avpro_source(&mut self, opened: &str, now: SystemTime) {
        let source = self.source_of(opened).unwrap_or_else(|| opened.to_owned());
        self.avpro_sources.retain(|_, at| {
            now.duration_since(*at)
                .is_ok_and(|age| age <= AVPRO_SOURCE_TTL)
        });
        if self.avpro_sources.len() >= MAX_AVPRO_SOURCES
            && let Some(oldest) = self
                .avpro_sources
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(known, _)| known.clone())
        {
            self.avpro_sources.remove(&oldest);
        }
        self.avpro_sources
            .insert(source_url::normalize(&source), now);
    }

    fn opened_by_avpro(&self, source: &str, now: SystemTime) -> bool {
        self.avpro_sources
            .get(&source_url::normalize(source))
            .is_some_and(|at| {
                now.duration_since(*at)
                    .is_ok_and(|age| age <= AVPRO_SOURCE_TTL)
            })
    }

    pub(super) fn on_non_avpro_error(
        &mut self,
        url: &str,
        kind: &'static str,
        now: SystemTime,
    ) -> bool {
        let is_recent = |source: &str| {
            self.dependencies
                .stats
                .as_ref()
                .is_some_and(|stats| stats.playback.recently_requested(source, now))
        };
        let current_unity = self
            .dependencies
            .og_hint
            .as_ref()
            .and_then(|hint| hint.record_current_unity_rejection(url, is_recent));
        let (source, canonical, next, delivery) = if let Some((next, served)) = current_unity {
            (
                served.source_url.clone(),
                served.resolved_url.clone(),
                Some(next),
                Some(served),
            )
        } else {
            if self.matches_open_video(url) {
                return false;
            }
            let source = self
                .relay_source(url)
                .or_else(|| self.source_of(url))
                .unwrap_or_else(|| url.to_owned());
            if !is_recent(&source) || self.opened_by_avpro(&source, now) {
                self.dependencies.log.line(&format!(
                    "[vrclog] world player error for another video url={} error={kind}",
                    redact_url(&source)
                ));
                return true;
            }
            let (next, delivery) = if let Some(hint) = &self.dependencies.og_hint {
                let request_id = self.origin(url).and_then(|origin| origin.correlation_id);
                let Some((next, delivery)) =
                    hint.record_player_rejection(&source, Some(url), request_id.as_deref())
                else {
                    return true;
                };
                (
                    Some(next),
                    delivery.filter(|served| served.correlation_id.is_some()),
                )
            } else {
                (None, None)
            };
            let canonical = delivery
                .as_ref()
                .map_or_else(|| self.canonical(url), |served| served.resolved_url.clone());
            (source, canonical, next, delivery)
        };
        if !self.first_failure_report(&source, now) && !matches!(next, Some(Rejection::Native(_))) {
            return true;
        }
        let first_failure = self
            .dependencies
            .stats
            .as_ref()
            .is_none_or(|stats| stats.playback.first_video_failure(&source, now));
        if first_failure {
            self.dependencies.console.video(
                vrcr_shared::console::VideoStatus::Failed,
                &source,
                "VRChat couldn't load the video.",
            );
        }
        let (correlation_id, evicted) = if let Some(served) = delivery {
            let evicted = served.evict(self.dependencies.cache.as_deref());
            (served.correlation_id, evicted)
        } else {
            let origin = self.origin(&canonical).or_else(|| self.origin(url));
            let evicted = self
                .dependencies
                .cache
                .as_ref()
                .map_or(0, |cache| cache.evict_by_url(&source));
            (origin.and_then(|origin| origin.correlation_id), evicted)
        };
        self.dependencies.mesh.send_playback_feedback(Feedback {
            url: canonical,
            kind: feedback::LOAD_FAILURE,
            ms_since_open: 0,
            delivered_height: None,
            detail: Some(kind.to_owned()),
            correlation_id,
            source_url: Some(source.clone()),
            signals: Some(crate::diagnostics::PlaybackSignals {
                player: Player::Unity.as_str(),
                gateway_wrapped: gateway_session(url).is_some(),
                relay_contacted: self.relay_contacted(url),
                audio_missing: self.audio_missing,
                stall_reason: None,
            }),
        });
        let next = match next {
            Some(Rejection::TryUnity) => "unity".to_owned(),
            Some(Rejection::Native(lease)) => {
                format!("native og_hint={}", crate::og_hint::lease_label(lease))
            }
            None => "none".to_owned(),
        };
        self.dependencies.console.log_write(
            Component::VrcLog,
            &format!(
                "load_failure player=non_avpro url={} evicted={evicted} next={next} error={kind}",
                redact_url(&source)
            ),
        );
        true
    }
}

pub(super) fn unity_video_error(line: &str, lower: &str) -> Option<String> {
    let label = if lower.contains("windowsvideomedia error") {
        "unity_media_error"
    } else if lower.contains("videoplayer cannot play") {
        "unity_cannot_play"
    } else if lower.contains("[video playback] error") {
        if has_access_denied(lower) {
            "access_denied"
        } else {
            GENERIC_VIDEO_ERROR
        }
    } else {
        return None;
    };
    Some(crate::diagnostics::labeled_error(label, line))
}

fn has_access_denied(lower: &str) -> bool {
    lower
        .split(|character: char| !character.is_ascii_alphanumeric())
        .any(|word| word == "accessdenied")
}

pub(super) fn world_player_error(line: &str, lower: &str) -> Option<&'static str> {
    if lower.contains("ratelimited") || lower.contains("rate limited") {
        return None;
    }
    if line.contains("Video Error: PlayerError") {
        Some("protv_player_error")
    } else if lower.contains("nowplaying") && line.contains("\"type\":\"mediaError\"") {
        Some("protv_media_error")
    } else if line.contains("Video error event: PlayerError")
        || line.contains("Error code: Player Error")
    {
        Some("videotxl_player_error")
    } else if lower.contains("usharpvideo")
        && (lower.contains("video error") || lower.contains("video failed"))
    {
        Some("usharpvideo_error")
    } else if line
        .split(|character: char| !character.is_ascii_alphanumeric())
        .any(|word| word == "PlayerError")
    {
        Some(GENERIC_PLAYER_ERROR)
    } else {
        None
    }
}
