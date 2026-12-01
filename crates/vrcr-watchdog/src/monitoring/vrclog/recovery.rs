use super::*;

impl VrcLogMonitor {
    pub(super) fn is_mid_play(&self, failed: &str, now: SystemTime) -> bool {
        self.confirmed_play.as_ref().is_some_and(|(url, at)| {
            url == failed
                && now
                    .duration_since(*at)
                    .is_ok_and(|played| played >= MID_PLAY_AFTER)
        })
    }

    pub fn mark_playback_failure(&self, reported: &str) -> Recovery {
        let canonical = self.canonical(reported);
        let is_local = local::is_play_url(reported);
        let attributed = !is_local && self.is_attributed(reported);
        let (evicted, og_hint_armed, source) =
            if let Some((_, served)) = self.served_delivery(reported) {
                let armed = self
                    .dependencies
                    .og_hint
                    .as_ref()
                    .and_then(|hint| hint.record_load_failure(&served.source_url))
                    .is_some();
                (
                    served.evict(self.dependencies.cache.as_deref()),
                    armed,
                    Some(served.source_url),
                )
            } else {
                let source = if is_local {
                    self.dependencies
                        .local
                        .as_ref()
                        .and_then(|plays| plays.failed(reported))
                } else {
                    self.origin(reported).map(|origin| origin.source_url)
                };
                let (evicted, lease) = source.as_deref().map_or((0, None), |source| {
                    crate::og_hint::arm(
                        self.dependencies.cache.as_deref(),
                        self.dependencies.og_hint.as_deref(),
                        source,
                    )
                });
                let target_evicted = self
                    .dependencies
                    .cache
                    .as_ref()
                    .map_or(0, |cache| cache.evict_by_url(&canonical));
                (evicted + target_evicted, lease.is_some(), source)
            };
        if attributed
            && let Some(gate) = &self.dependencies.health
            && gate.record_playback_failure(source.as_deref().unwrap_or(&canonical))
                == Transition::Opened
        {
            self.dependencies.console.resolver_paused();
            self.dependencies.console.log_warn(
                Component::VrcLog,
                &format!(
                    "resolver paused -- {} different videos failed to play; VRChat's own resolver takes over while things recover",
                    health::OPEN_THRESHOLD
                ),
            );
        }
        Recovery {
            evicted,
            og_hint_armed,
        }
    }

    pub(super) fn mark_mid_play_failure(&self, reported: &str) -> Recovery {
        let canonical = self.canonical(reported);
        let cache = self.dependencies.cache.as_deref();
        let (evicted, source) = if let Some((_, served)) = self.served_delivery(reported) {
            (served.evict(cache), Some(served.source_url))
        } else {
            let source = self.origin(reported).map(|origin| origin.source_url);
            let evicted = cache.map_or(0, |cache| {
                cache.evict_by_url(&canonical)
                    + source
                        .as_deref()
                        .map_or(0, |source| cache.evict_by_url(source))
            });
            (evicted, source)
        };
        let og_hint_armed = source
            .zip(self.dependencies.og_hint.as_ref())
            .and_then(|(source, hint)| hint.record_mid_play_failure(&source))
            .is_some();
        Recovery {
            evicted,
            og_hint_armed,
        }
    }
}
