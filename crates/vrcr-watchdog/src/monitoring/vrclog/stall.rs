use super::startup::external_video_url;
use super::*;
use vrcr_shared::wire::Player;

impl VrcLogMonitor {
    pub(super) fn on_silent_stall(&mut self, opened: &str, ms: i32, now: SystemTime) {
        let reported = self.canonical(opened);
        self.dependencies.console.video(
            vrcr_shared::console::VideoStatus::Stalled,
            &reported,
            "The video stopped loading in VRChat.",
        );
        if self.handle_wedged_relay(opened, ms) {
            self.clear_playback();
            return;
        }
        let stall_reason = self.stall_reason(opened);
        let height = self.delivered_height(&reported, now);
        self.send_tagged(opened, feedback::SILENT_STALL, (ms, height), stall_reason);
        if let Some(stats) = &self.dependencies.stats {
            stats.playback.close(
                self.active_playback_id.as_deref().unwrap_or(&reported),
                "error",
                now,
                &self.dependencies.console,
            );
        }
        self.clear_playback();
        let recovery = self.mark_playback_failure(opened);
        self.dependencies.console.log_warn(
            Component::VrcLog,
            &format!(
                "silent_stall ms={ms} url={}{}{}",
                redact_url(&reported),
                recovery.suffix(),
                stall_reason.map_or_else(String::new, |reason| format!(" reason={reason}")),
            ),
        );
    }

    fn stall_reason(&self, opened: &str) -> Option<&'static str> {
        if self.audio_missing {
            Some("no_audio")
        } else if self
            .dependencies
            .relay_wedge
            .as_ref()
            .is_some_and(|wedge| wedge.activity.wedged_port(opened).is_some())
        {
            Some("relay_wedged")
        } else if self.untrusted_urls.blocking() && external_video_url(opened) {
            Some("untrusted_url")
        } else {
            None
        }
    }

    pub(super) fn relay_contacted(&self, url: &str) -> bool {
        self.dependencies
            .relay_wedge
            .as_ref()
            .is_some_and(|wedge| wedge.activity.contacted(url))
            || self.dependencies.stats.as_ref().is_some_and(|stats| {
                stats
                    .playback
                    .context(url)
                    .is_some_and(|context| context.relay_contacted)
            })
    }

    fn signals(
        &self,
        url: &str,
        kind: &str,
        stall_reason: Option<&'static str>,
    ) -> crate::diagnostics::PlaybackSignals {
        let opened_by_avpro = kind == feedback::SILENT_STALL
            || [&self.active, &self.last_opening]
                .into_iter()
                .flatten()
                .any(|(opened, _)| opened == url);
        let player = self.served_delivery(url).map_or(
            if opened_by_avpro {
                Player::AvPro
            } else {
                Player::Unknown
            },
            |(player, _)| player,
        );
        crate::diagnostics::PlaybackSignals {
            player: player.as_str(),
            gateway_wrapped: url::Url::parse(url.trim())
                .is_ok_and(|parsed| parsed.host_str().is_some_and(is_local_gateway_host)),
            relay_contacted: stall_reason != Some("relay_wedged") && self.relay_contacted(url),
            audio_missing: self.audio_missing,
            stall_reason,
        }
    }

    pub fn handle_wedged_relay(&self, opened: &str, ms: i32) -> bool {
        let Some(wedge) = &self.dependencies.relay_wedge else {
            return false;
        };
        let Some(port) = wedge.activity.wedged_port(opened) else {
            return false;
        };
        let handled = (wedge.on_wedged)(port);
        self.dependencies.console.log_warn(
            Component::VrcLog,
            &format!(
                "relay_pool_wedged ms={ms} port={port}: VRChat never reached the local relay{}",
                if handled {
                    ""
                } else {
                    "; counting as a failed play"
                }
            ),
        );
        handled
    }

    pub(super) fn send(&self, url: &str, kind: &'static str, ms: i32, height: Option<i32>) {
        self.send_tagged(url, kind, (ms, height), None);
    }

    fn send_tagged(
        &self,
        url: &str,
        kind: &'static str,
        (ms, height): (i32, Option<i32>),
        stall_reason: Option<&'static str>,
    ) {
        if local::is_play_url(url) {
            return;
        }
        let origin = self.origin(url);
        let fallback = match kind {
            feedback::LOAD_FAILURE => Some("loading_failed"),
            feedback::SILENT_STALL => Some("silent_stall"),
            _ => None,
        };
        self.dependencies.mesh.send_playback_feedback(Feedback {
            url: self.canonical(url),
            kind,
            ms_since_open: ms,
            delivered_height: height,
            detail: fallback.map(|fallback| {
                self.player_error
                    .clone()
                    .unwrap_or_else(|| fallback.to_owned())
            }),
            correlation_id: origin
                .as_ref()
                .and_then(|origin| origin.correlation_id.clone()),
            source_url: origin.map(|origin| origin.source_url),
            signals: fallback.map(|_| self.signals(url, kind, stall_reason)),
        });
    }
}
