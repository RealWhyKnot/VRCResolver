use super::non_avpro::{
    GENERIC_PLAYER_ERROR, GENERIC_VIDEO_ERROR, player_error_url, unity_video_error,
    world_player_error,
};
use super::startup::external_video_url;
use super::unity_route::is_room_change;
use super::*;
use vrcr_shared::wire::Player;

const VRCHAT_INTERNAL_ASSET_HOSTS: [&str; 4] = [
    "files.vrchat.cloud",
    "api.vrchat.cloud",
    "assets.vrchat.com",
    "d348imysud55la.cloudfront.net",
];

fn is_vrchat_internal_asset_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    VRCHAT_INTERNAL_ASSET_HOSTS.iter().any(|domain| {
        lower == *domain
            || lower
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

impl VrcLogMonitor {
    pub(super) fn process_line(&mut self, line: &str, now: SystemTime) {
        if !is_candidate_log_line(line) {
            return;
        }
        if is_room_change(line) {
            self.forget_player_routes();
            self.stop_watching("world_change", now);
            return;
        }
        if line.contains("uSpeak: SetInputDevice ")
            && let Some(captures) = AUDIO_DEVICE_COUNT.captures(line)
        {
            self.on_audio_count(&captures[1] == "0");
            return;
        }
        if vrcr_shared::url_guard::contains_ignore_case(line, "[avprovideo]")
            && let Some(captures) = AVPRO_OPENING.captures(line)
        {
            self.on_opening(captures[1].to_owned(), now);
            return;
        }
        if let Some((_, resolved)) = line.split_once("[Video Playback] URL '")
            && let Some((source, result)) = resolved.split_once("' resolved to '")
            && let Some((result, _)) = result.split_once('\'')
        {
            self.on_native_resolution(source, result, now);
            return;
        }
        if let Some((_, height)) = parse_observed_resolution(line)
            && let Some((url, opened_at)) = self.active.clone()
        {
            self.on_playback_observed(
                &url,
                opened_at,
                Some(height),
                AVPRO_PLAYBACK_RESOLUTION.is_match(line),
                now,
            );
            return;
        }
        if is_audio_only_playback_path(line)
            && let Some((url, opened_at)) = self.active.clone()
            && self.is_audio_only_target(&url)
        {
            self.on_playback_observed(&url, opened_at, None, true, now);
            return;
        }
        let lower = line.to_ascii_lowercase();
        self.observe_untrusted_urls(line, &lower);
        if self.player_error.is_none()
            && let Some(error) = unity_video_error(line, &lower)
        {
            self.player_error = Some(error);
        }
        if line.contains("[AVProVideo] Error:") {
            let error = crate::diagnostics::player_error(line);
            if line.contains("Loading failed") {
                if let Some((url, _)) = player_error_url(line)
                    && self.on_explicit_avpro_failure(url, &error, now)
                {
                    return;
                }
                self.player_error = Some(error);
                self.on_load_failed(now, true);
            } else {
                self.player_error = Some(error);
            }
            return;
        }
        if let Some(kind) = world_player_error(line, &lower) {
            if let Some((url, parsed)) = player_error_url(line) {
                if parsed.host_str().is_some_and(source_url::is_spotify_host)
                    && self.on_unrequested_spotify_error(url, &lower, now)
                {
                    return;
                }
                if self.on_explicit_avpro_failure(url, kind, now) {
                    return;
                }
                if self.on_non_avpro_error(url, kind, now) {
                    return;
                }
            } else if kind == GENERIC_PLAYER_ERROR {
                return;
            }
            if self
                .player_error
                .as_deref()
                .is_none_or(|current| current.split(',').next() == Some(GENERIC_VIDEO_ERROR))
            {
                self.player_error = Some(kind.to_owned());
            }
            self.on_load_failed(now, false);
        }
    }

    fn on_playback_observed(
        &mut self,
        url: &str,
        opened_at: SystemTime,
        height: Option<i32>,
        from_playback_path: bool,
        now: SystemTime,
    ) {
        if from_playback_path && std::mem::replace(&mut self.has_playback_path, true) {
            if let Some(height) = height {
                self.dependencies.log.line(&format!(
                    "[vrclog] ignored another player's playback path height={height} active={}",
                    redact_url(url)
                ));
            } else {
                self.dependencies.log.line(&format!(
                    "[vrclog] ignored another player's playback path audio_only active={}",
                    redact_url(url)
                ));
            }
            return;
        }
        self.stall = None;
        let canonical = self.canonical(url);
        if let Some(height) = height {
            self.remember_delivered_height(&canonical, height, now);
        }
        self.confirm_playback(url);
        self.confirm_route(url);
        if self
            .confirmed_play
            .as_ref()
            .is_none_or(|(known, _)| *known != canonical)
        {
            self.confirmed_play = Some((canonical.clone(), now));
        }
        if height.is_some() {
            self.start_playing(&canonical, opened_at, now);
        }
        self.send(url, feedback::PLAYING, elapsed_ms(opened_at, now), height);
    }

    fn on_native_resolution(&mut self, source: &str, result: &str, now: SystemTime) {
        if self.wrapper_hint_shown || !external_video_url(result) {
            return;
        }
        if self
            .dependencies
            .stats
            .as_ref()
            .is_some_and(|stats| !stats.playback.recently_requested(source, now))
            && self
                .dependencies
                .wrapper_missing
                .as_ref()
                .is_some_and(|check| check())
        {
            self.dependencies.console.event(Notice::VideoWrapperMissing);
            self.wrapper_hint_shown = true;
        }
    }

    pub(super) fn on_audio_count(&mut self, missing: bool) {
        let console = &self.dependencies.console;
        if missing && !self.audio_missing {
            let audio = (self.dependencies.audio)();
            if audio.blocks_playback() {
                console.event(vrcr_shared::console::Notice::NoSound);
                console.log_error(
                    Component::VrcLog,
                    &format!(
                        "VRChat has no sound output: {}. Videos will fail to load until you {NO_SOUND_FIX}",
                        audio::no_sound_reason(&audio)
                    ),
                );
            } else {
                console.event(vrcr_shared::console::Notice::AudioUnavailable);
                console.log_warn(
                    Component::VrcLog,
                    "VRChat found no audio devices; AVPro videos can fail to load until Windows audio recovers",
                );
            }
        } else if !missing && self.audio_missing {
            console.event(vrcr_shared::console::Notice::AudioRestored);
            console.log_write(Component::VrcLog, "VRChat's audio devices are back");
        }
        self.audio_missing = missing;
    }

    pub fn origin(&self, url: &str) -> Option<Origin> {
        if url.trim().is_empty() {
            return None;
        }
        if let Some((_, served)) = self.served_delivery(url) {
            return Some(served.origin());
        }
        self.dependencies
            .emitted
            .as_ref()
            .and_then(|map| map.origin_by_url(url))
            .or_else(|| {
                self.dependencies
                    .cache
                    .as_ref()
                    .and_then(|cache| cache.source_url_for_resolved(&self.canonical(url)))
                    .map(|source_url| Origin {
                        source_url,
                        correlation_id: None,
                    })
            })
    }

    pub(super) fn served_delivery(
        &self,
        url: &str,
    ) -> Option<(vrcr_shared::wire::Player, ServedDelivery)> {
        self.dependencies.emitted.as_ref()?.delivery_by_url(url)
    }

    pub(super) fn source_of(&self, url: &str) -> Option<String> {
        if local::is_play_url(url) {
            return self
                .dependencies
                .local
                .as_ref()
                .and_then(|plays| plays.source(url));
        }
        self.origin(url)
            .map(|origin| origin.source_url)
            .or_else(|| self.relay_source(url))
    }

    pub(super) fn on_opening(&mut self, opened: String, now: SystemTime) {
        if !self.is_attributed(&opened) && is_vrchat_internal_asset_url(&opened) {
            return;
        }
        self.remember_avpro_source(&opened, now);
        let canonical = self.canonical(&opened);
        if let Some(stats) = &self.dependencies.stats {
            stats.playback.reset_video_failure(&canonical);
        }
        if let Some((previous, _)) = &self.active
            && let Some(stats) = &self.dependencies.stats
        {
            stats.playback.close(
                self.active_playback_id.as_deref().unwrap_or(previous),
                "replaced",
                now,
                &self.dependencies.console,
            );
        }
        self.active_playback_id = self
            .dependencies
            .stats
            .as_ref()
            .and_then(|stats| {
                stats
                    .playback
                    .context(&opened)
                    .or_else(|| stats.playback.context(&canonical))
            })
            .map(|context| context.playback_id)
            .filter(|id| id != "unknown");
        self.player_error = None;
        self.last_opening = Some((opened.clone(), now));
        self.active = Some((opened.clone(), now));
        self.has_playback_path = false;
        self.playing = None;
        self.confirmed_play = None;
        self.stall = Some(Stall {
            url: opened,
            at: now,
        });
    }

    fn on_explicit_avpro_failure(&mut self, url: &str, kind: &str, now: SystemTime) -> bool {
        if !matches!(self.served_delivery(url), Some((Player::AvPro, _))) {
            return false;
        }
        let previous = self.player_error.replace(kind.to_owned());
        let matches_open = self.matches_open_video(url);
        let ms = self
            .active
            .as_ref()
            .filter(|_| matches_open)
            .map_or(0, |(_, at)| elapsed_ms(*at, now));
        self.report_load_failure(url, ms, now);
        if matches_open {
            self.close_failed_playback(now);
        }
        self.player_error = previous;
        true
    }

    pub(super) fn on_load_failed(&mut self, now: SystemTime, from_avpro: bool) {
        let recent = self
            .last_opening
            .take_if(|(_, at)| {
                now.duration_since(*at)
                    .map_or(true, |duration| duration <= AVPRO_OPEN_FAIL_WINDOW)
            })
            .or_else(|| {
                self.stall
                    .as_ref()
                    .map(|stall| (stall.url.clone(), stall.at))
            })
            .or_else(|| self.active.clone().filter(|_| from_avpro));
        if let Some((observed, at)) = recent {
            self.report_load_failure(&observed, elapsed_ms(at, now), now);
        } else {
            self.stall = None;
            self.dependencies.log.line(&format!(
                "[vrclog] {} with no open video error={}",
                if from_avpro {
                    "load_failure"
                } else {
                    "world player error"
                },
                self.player_error.as_deref().unwrap_or("loading_failed")
            ));
            return;
        }
        self.close_failed_playback(now);
    }

    fn close_failed_playback(&mut self, now: SystemTime) {
        if let Some((url, _)) = &self.active
            && let Some(stats) = &self.dependencies.stats
        {
            stats.playback.close(
                self.active_playback_id.as_deref().unwrap_or(url),
                "error",
                now,
                &self.dependencies.console,
            );
        }
        self.clear_playback();
    }

    pub(super) fn report_load_failure(&mut self, observed: &str, ms: i32, now: SystemTime) {
        let failed = self.canonical(observed);
        let first_failure = self
            .dependencies
            .stats
            .as_ref()
            .is_none_or(|stats| stats.playback.first_video_failure(&failed, now));
        if first_failure {
            self.dependencies.console.video(
                vrcr_shared::console::VideoStatus::Failed,
                &failed,
                "VRChat couldn't load the video.",
            );
        }
        if external_video_url(observed) && self.setup_hint_due(now) {
            self.dependencies
                .console
                .event(Notice::PublicVideoSetupMissing);
            self.setup_hint.shown = true;
        }
        if self.audio_missing {
            let audio = (self.dependencies.audio)();
            if audio.blocks_playback() {
                self.dependencies.console.log_error(
                    Component::VrcLog,
                    &format!(
                        "video failed to load because VRChat has no sound output: {}. To fix it, {NO_SOUND_FIX} (not a resolver fault)",
                        audio::no_sound_reason(&audio)
                    ),
                );
                self.dependencies.log.line(&format!(
                    "[vrclog] load_failure_no_sound_output ms={ms} state={} url={}",
                    audio.state.name(),
                    redact_url(&failed)
                ));
                return;
            }
        }
        let height = self.delivered_height(&failed, now);
        let exact_delivery = self.served_delivery(observed).is_some();
        let failure_key = if exact_delivery { observed } else { &failed };
        if self.first_failure_report(failure_key, now) {
            self.send(observed, feedback::LOAD_FAILURE, ms, height);
        } else if exact_delivery {
            return;
        }
        let mid_play = self.is_mid_play(&failed, now);
        let recovery = if mid_play {
            self.mark_mid_play_failure(observed)
        } else {
            self.mark_playback_failure(observed)
        };
        self.dependencies.console.log_write(
            Component::VrcLog,
            &format!(
                "load_failure ms={ms} url={}{} error={}{}",
                redact_url(&failed),
                recovery.suffix(),
                self.player_error.as_deref().unwrap_or("loading_failed"),
                if mid_play { " stage=mid_play" } else { "" },
            ),
        );
    }

    pub(super) fn first_failure_report(&mut self, url: &str, now: SystemTime) -> bool {
        self.reported_failures.retain(|_, at| {
            now.duration_since(*at)
                .is_ok_and(|age| age < REPEAT_FAILURE_QUIET)
        });
        if self.reported_failures.contains_key(url) {
            return false;
        }
        if self.reported_failures.len() >= MAX_REPORTED_FAILURES
            && let Some(oldest) = self
                .reported_failures
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(known, _)| known.clone())
        {
            self.reported_failures.remove(&oldest);
        }
        self.reported_failures.insert(url.to_owned(), now);
        true
    }

    pub(super) fn clear_playback(&mut self) {
        self.active_playback_id = None;
        self.last_opening = None;
        self.stall = None;
        self.playing = None;
        self.confirmed_play = None;
        self.active = None;
    }

    pub fn next_deadline(&self) -> Option<SystemTime> {
        let stall = self
            .stall
            .as_ref()
            .map(|stall| self.startup_deadline(stall));
        let playing = self.playing.as_ref().map(|playing| playing.next);
        match (stall, playing) {
            (Some(stall_at), Some(next_at)) => Some(stall_at.min(next_at)),
            (stall_at, next_at) => stall_at.or(next_at),
        }
    }

    pub fn fire_due(&mut self, now: SystemTime) {
        if let Some(stats) = &self.dependencies.stats {
            stats.playback.expire(now, &self.dependencies.console);
        }
        if self
            .stall
            .as_ref()
            .is_some_and(|stall| now >= self.startup_deadline(stall))
            && let Some(stall) = self.stall.take()
        {
            self.on_silent_stall(&stall.url, elapsed_ms(stall.at, now), now);
        }
        if self
            .playing
            .as_ref()
            .is_some_and(|playing| now >= playing.next)
            && let Some(playing) = self.playing.take()
            && let Some(height) = self.delivered_height(&playing.url, now)
            && let Some((opened, _)) = &self.active
        {
            self.send(
                opened,
                feedback::PLAYING,
                elapsed_ms(playing.opened_at, now),
                Some(height),
            );
            self.playing = Some(Playing {
                next: now + PLAYING_FEEDBACK_INTERVAL,
                ..playing
            });
        }
    }

    pub(super) fn start_playing(&mut self, url: &str, opened_at: SystemTime, now: SystemTime) {
        if url.trim().is_empty()
            || self
                .playing
                .as_ref()
                .is_some_and(|playing| playing.url == url)
        {
            return;
        }
        self.playing = Some(Playing {
            url: url.to_owned(),
            opened_at,
            next: now + PLAYING_FEEDBACK_INTERVAL,
        });
    }

    pub(super) fn remember_delivered_height(&mut self, url: &str, height: i32, now: SystemTime) {
        if url.trim().is_empty() || height <= 0 {
            return;
        }
        self.delivered.insert(url.to_owned(), (height, now));
        self.delivered
            .retain(|_, (_, at)| !delivered_height_expired(*at, now));
        while self.delivered.len() > MAX_DELIVERED_HEIGHT_ENTRIES {
            let Some(oldest) = self
                .delivered
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.delivered.remove(&oldest);
        }
    }

    pub(super) fn delivered_height(&mut self, url: &str, now: SystemTime) -> Option<i32> {
        if url.trim().is_empty() {
            return None;
        }
        let (height, at) = *self.delivered.get(url)?;
        if delivered_height_expired(at, now) {
            self.delivered.remove(url);
            return None;
        }
        Some(height)
    }

    pub(super) fn stop_watching(&mut self, reason: &str, now: SystemTime) {
        let watched = self
            .active
            .take()
            .map(|(other_url, _)| other_url)
            .or_else(|| self.last_opening.as_ref().map(|(url, _)| url.clone()));
        self.stall = None;
        self.playing = None;
        self.confirmed_play = None;
        self.last_opening = None;
        let playback_id = self.active_playback_id.take();
        if let Some(url) = watched {
            if let Some(stats) = &self.dependencies.stats {
                stats.playback.close(
                    playback_id.as_deref().unwrap_or(&url),
                    "player_closed",
                    now,
                    &self.dependencies.console,
                );
            }
            self.dependencies.log.line(&format!(
                "[vrclog] stopped watching {} reason={reason}",
                redact_url(&url)
            ));
        }
    }
}

fn delivered_height_expired(at: SystemTime, now: SystemTime) -> bool {
    now.duration_since(at)
        .is_ok_and(|age| age > DELIVERED_HEIGHT_TTL)
}
