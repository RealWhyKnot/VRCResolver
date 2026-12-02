use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use vrcr_shared::console::{Color, Component, Console};

use crate::settings::Store;

pub const ON_NOTICE: &str = "Error reports are on. Type reports off to stop sending them.";
pub const OFF_NOTICE: &str = "Error reports are off. Type reports on to help fix bugs.";
pub const FORCED_NOTICE: &str = "Error reports are on for this run because VRCRESOLVER_ANONYMOUS_REPORTING=1 is set. Type reports off to turn them off for this run.";
pub const FORCED_BY_ENVIRONMENT: &str = "1";

#[derive(Clone, Default)]
pub struct ReportsSwitch {
    is_on: Arc<AtomicBool>,
    is_forced: Arc<AtomicBool>,
}

impl ReportsSwitch {
    pub fn new(is_on: bool) -> ReportsSwitch {
        ReportsSwitch {
            is_on: Arc::new(AtomicBool::new(is_on)),
            is_forced: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.is_on.load(Ordering::Acquire)
    }

    pub fn is_forced(&self) -> bool {
        self.is_forced.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, is_on: bool) {
        self.is_on.store(is_on, Ordering::Release);
    }

    pub fn seed(&self, settings: &Store, environment: Option<&str>, console: &Console) {
        let is_forced = environment == Some(FORCED_BY_ENVIRONMENT);
        self.is_forced.store(is_forced, Ordering::Release);
        if is_forced {
            console.log_write(
                Component::Report,
                "error reports on for this run (VRCRESOLVER_ANONYMOUS_REPORTING=1)",
            );
        }
        self.set_enabled(is_forced || settings.reports_enabled());
    }

    pub fn record_choice(&self, settings: &Store, is_on: bool) -> std::io::Result<()> {
        self.is_forced.store(false, Ordering::Release);
        self.set_enabled(is_on);
        settings.record_reports_choice(is_on)
    }

    pub fn notice(&self) -> &'static str {
        if self.is_forced() && self.is_enabled() {
            FORCED_NOTICE
        } else {
            notice(self.is_enabled())
        }
    }
}

pub fn notice(is_on: bool) -> &'static str {
    if is_on { ON_NOTICE } else { OFF_NOTICE }
}

pub fn announce_switch(console: &Console, switch: &ReportsSwitch) {
    announce_sentence(console, switch.notice());
}

fn announce_sentence(console: &Console, sentence: &str) {
    console.log_write(Component::Report, sentence);
    console.notice(Color::Gray, sentence);
}
