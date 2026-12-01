pub(crate) mod mesh;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use vrcr_watchdog::clock::Now;

#[derive(Clone)]
pub(crate) struct ManualClock(Arc<Mutex<SystemTime>>);

impl ManualClock {
    pub(crate) fn at(time: SystemTime) -> ManualClock {
        ManualClock(Arc::new(Mutex::new(time)))
    }

    pub(crate) fn utc(secs_since_epoch: u64) -> ManualClock {
        ManualClock::at(UNIX_EPOCH + Duration::from_secs(secs_since_epoch))
    }

    pub(crate) fn now(&self) -> Now {
        let clock = std::sync::Arc::clone(&self.0);
        Arc::new(move || {
            *clock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        })
    }

    pub(crate) fn get(&self) -> SystemTime {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn advance(&self, duration: Duration) {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard += duration;
    }
}

pub(crate) const UNIX_2026_05_22: u64 = 1_779_444_000;
pub(crate) const UNIX_2026_09_29: u64 = 1_790_704_800;
pub(crate) const UNIX_2026_08_21: u64 = 1_787_313_600;
