use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use vrcr_shared::console::{Color, Component, Console};

use crate::settings::Store;

pub const CLI_FLAG: &str = "--allow-adult";
pub const ENVIRONMENT_NAME: &str = "ALLOW_ADULT";
pub const FORCED_BY_ENVIRONMENT: &str = "1";
pub const ON_NOTICE: &str = "18+ content is on. Type adult off to block 18+ sites like Fansly.";
pub const OFF_NOTICE: &str =
    "18+ content is off. Type adult on or start with --allow-adult to allow 18+ sites like Fansly.";
pub const FORCED_NOTICE: &str =
    "18+ content is on for this run. Type adult off to turn it off for this run.";

pub fn has_cli_flag(arguments: &[String]) -> bool {
    arguments.iter().any(|argument| argument == CLI_FLAG)
}

#[derive(Clone, Default)]
pub struct AdultSwitch {
    is_on: Arc<AtomicBool>,
    is_forced: Arc<AtomicBool>,
}

impl AdultSwitch {
    pub fn new(is_on: bool) -> AdultSwitch {
        AdultSwitch {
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

    pub fn seed(
        &self,
        settings: &Store,
        cli_flag: bool,
        environment: Option<&str>,
        console: &Console,
    ) {
        let env_enabled = environment.map(str::trim) == Some(FORCED_BY_ENVIRONMENT);
        let is_forced = cli_flag || env_enabled;
        self.is_forced.store(is_forced, Ordering::Release);
        if is_forced {
            let source = if cli_flag {
                CLI_FLAG
            } else {
                "VRCRESOLVER_ALLOW_ADULT=1"
            };
            console.log_write(
                Component::Terminal,
                &format!("18+ content enabled for this run ({source})"),
            );
            console.notice(Color::Gray, FORCED_NOTICE);
        }
        self.set_enabled(is_forced || settings.allow_adult());
    }

    pub fn record_choice(&self, settings: &Store, is_on: bool) -> std::io::Result<()> {
        self.is_forced.store(false, Ordering::Release);
        self.set_enabled(is_on);
        settings.set_allow_adult(is_on)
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
