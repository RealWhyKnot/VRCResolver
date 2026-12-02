use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use vrcr_shared::console::{Color, Component, Console};

use super::reports_dialog::ReportsDecision;
use crate::reports::{self, ReportsSwitch};
use crate::settings::Store;

pub type Prompt = Arc<dyn Fn(&CancellationToken) -> ReportsDecision + Send + Sync>;

#[derive(Clone)]
pub struct ReportsPrompter {
    pub settings: Arc<Store>,
    pub switch: ReportsSwitch,
    pub interactive: bool,
    pub closing: CancellationToken,
    pub console: Console,
    pub prompt: Prompt,
}

impl ReportsPrompter {
    pub fn should_ask(&self) -> bool {
        self.interactive
            && !self.closing.is_cancelled()
            && !self.switch.is_forced()
            && !self.settings.reports_prompted()
    }

    pub fn ask(&self) -> Option<ReportsDecision> {
        if !self.should_ask() {
            return None;
        }
        let decision = (self.prompt)(&self.closing);
        if self.closing.is_cancelled() {
            return Some(ReportsDecision::Dismissed);
        }
        let is_on = match decision {
            ReportsDecision::Enable => true,
            ReportsDecision::KeepOff => false,
            ReportsDecision::Dismissed => return Some(ReportsDecision::Dismissed),
        };
        if let Err(error) = self.switch.record_choice(&self.settings, is_on) {
            self.console.log_warn(
                Component::Report,
                &format!("could not save the error reports choice: {error}"),
            );
            self.console.notice(
                Color::Yellow,
                "Couldn't save your error reports choice. You'll be asked again next time.",
            );
        }
        Some(decision)
    }

    pub fn announce(&self) {
        reports::announce_switch(&self.console, &self.switch);
    }
}

pub async fn ask_and_announce(prompter: ReportsPrompter) {
    if prompter.should_ask() {
        let asking = prompter.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || asking.ask()).await {
            prompter.console.log_warn(
                Component::Report,
                &format!("error reports prompt stopped unexpectedly: {error}"),
            );
        }
    }
    if prompter.closing.is_cancelled() {
        return;
    }
    prompter.announce();
}
