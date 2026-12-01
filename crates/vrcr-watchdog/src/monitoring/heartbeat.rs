use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use vrcr_shared::console::{Component, Console};
use vrcr_shared::log::Log;

use crate::clock::Now;
use crate::display::format_bytes;
use crate::stats::{Activity, Stats};

pub const INTERVAL: Duration = Duration::from_secs(30 * 60);
pub const QUIET_WINDOW: Duration = Duration::from_secs(5 * 60);

pub fn format_uptime(up: Duration) -> String {
    let secs = up.as_secs();
    let (days, hours, minutes) = (secs / 86_400, secs / 3_600, secs / 60);
    if days >= 1 {
        format!("{days}d{}h", hours % 24)
    } else if hours >= 1 {
        format!("{hours}h{}m", minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

pub fn line(up: Duration, mesh_connected: bool, activity: &Activity, cache_size: usize) -> String {
    let mut text = format!(
        "up={} mesh={}",
        format_uptime(up),
        if mesh_connected {
            "connected"
        } else {
            "disconnected"
        }
    );
    if activity.resolves_total > 0 {
        let _ = write!(text, " resolves={}", activity.resolves_total);
        if activity.resolves_via_lh_yt > 0 {
            let _ = write!(text, " ({} local video)", activity.resolves_via_lh_yt);
        }
    }
    if activity.bytes_estimate_total > 0 {
        let _ = write!(
            text,
            " video={}",
            format_bytes(activity.bytes_estimate_total)
        );
    }
    if cache_size > 0 || activity.resolves_cache_hits > 0 {
        let _ = write!(
            text,
            " cache={cache_size}({}hits)",
            activity.resolves_cache_hits
        );
    }
    if activity.reconnects > 0 {
        let _ = write!(text, " reconnects={}", activity.reconnects);
    }
    text
}

pub struct Heartbeat {
    pub stats: Arc<Stats>,
    pub mesh_connected: Box<dyn Fn() -> bool + Send + Sync>,
    pub cache_size: Box<dyn Fn() -> usize + Send + Sync>,
    pub now: Now,
    pub console: Console,
    pub log: Log,
}

impl Heartbeat {
    pub fn tick(&self) -> Option<String> {
        let now = (self.now)();
        let recent = self.log.last_write().is_some_and(|time| {
            now.duration_since(time)
                .map_or(true, |duration| duration < QUIET_WINDOW)
        });
        if recent {
            return None;
        }
        let up = now.duration_since(self.stats.started).unwrap_or_default();
        let text = line(
            up,
            (self.mesh_connected)(),
            &self.stats.activity(),
            (self.cache_size)(),
        );
        self.console.log_write(Component::Heartbeat, &text);
        Some(text)
    }

    pub fn spawn(self: Arc<Self>, interval: Duration, cancel: CancellationToken) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(interval) => {}
                }
                self.tick();
            }
        })
    }
}
