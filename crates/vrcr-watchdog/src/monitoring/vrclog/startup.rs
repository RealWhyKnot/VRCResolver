use super::*;
use vrcr_shared::wire::MediaKind;

const STARTUP_GRACE: Duration = Duration::from_secs(30);

pub(super) struct Stall {
    pub url: String,
    pub at: SystemTime,
}

impl VrcLogMonitor {
    pub(super) fn startup_deadline(&self, stall: &Stall) -> SystemTime {
        let contacted = self.dependencies.relay_wedge.as_ref().is_some_and(|relay| {
            let observed_since = stall.at.checked_sub(POLL_INTERVAL * 2).unwrap_or(stall.at);
            relay.activity.get_since(&stall.url, observed_since)
        });
        let direct_live = url::Url::parse(&stall.url).is_ok_and(|url| {
            matches!(url.scheme(), "rtsp" | "rtsps" | "rtspt")
                || (matches!(url.scheme(), "http" | "https")
                    && url
                        .host_str()
                        .is_some_and(|host| !is_local_gateway_host(host))
                    && matches!(
                        url.path().to_ascii_lowercase().rsplit('.').next(),
                        Some("m3u8" | "mpd")
                    ))
        });
        let window = if self.dependencies.silent_stall_window >= DEFAULT_SILENT_STALL_WINDOW
            && (contacted || direct_live)
        {
            self.dependencies.silent_stall_window.max(STARTUP_GRACE)
        } else {
            self.dependencies.silent_stall_window
        };
        stall.at + window
    }

    pub(super) fn is_audio_only_target(&self, url: &str) -> bool {
        let canonical = self.canonical(url);
        let known = self
            .served_delivery(url)
            .map(|(_, delivery)| delivery.media_kind)
            .or_else(|| {
                self.dependencies
                    .emitted
                    .as_deref()
                    .map(|emitted| emitted.media_kind_by_url(url))
            })
            .unwrap_or(MediaKind::Unknown);
        match known {
            MediaKind::AudioOnly => true,
            MediaKind::Video => false,
            MediaKind::Unknown => {
                is_audio_only_url(url)
                    || is_audio_only_url(&canonical)
                    || self
                        .source_of(url)
                        .is_some_and(|source| is_audio_only_url(&source))
            }
        }
    }
}

pub(super) fn external_video_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| {
        url.host_str().is_some_and(|host| {
            !host
                .trim_end_matches('.')
                .eq_ignore_ascii_case(GATEWAY_HOST)
        })
    })
}
