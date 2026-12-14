use std::time::{Instant, SystemTime};

use vrcr_shared::console::{Component, Console};
use vrcr_shared::wire::{ResolveRequest, ResolveResponse};

use super::{PlaybackLog, host, token};

pub struct ResolveTrace<'trace> {
    pub request: ResolveRequest,
    pub reason: &'static str,
    pub sent: &'static str,
    pub retried: bool,
    pub finished: bool,
    started: Instant,
    playback: &'trace PlaybackLog,
    console: &'trace Console,
}

impl<'trace> ResolveTrace<'trace> {
    pub fn new(
        request: &ResolveRequest,
        playback: &'trace PlaybackLog,
        console: &'trace Console,
    ) -> Self {
        playback.resolving(request, SystemTime::now(), console);
        Self {
            request: request.clone(),
            reason: "request_cancelled",
            sent: "none",
            retried: false,
            finished: false,
            started: Instant::now(),
            playback,
            console,
        }
    }

    pub fn fallback(&mut self, reason: &'static str) {
        self.reason = reason;
        self.sent = "fallback_native";
        self.finished = true;
        self.console.log_write(
            Component::Ipc,
            &format!(
                "resolve fallback req={} kind=resolve host={} decision=fallback_native reason={} elapsed_ms={} retry={}",
                token(&self.request.id),
                host(&self.request.url),
                self.reason,
                self.started.elapsed().as_millis(),
                self.retried,
            ),
        );
        self.playback.close(
            &self.request.id,
            "resolve_fallback",
            SystemTime::now(),
            self.console,
        );
    }

    pub fn reply(&mut self, frame: &[u8], cached: bool) {
        match serde_json::from_slice::<ResolveResponse>(frame) {
            Ok(response) => self.reply_parsed(&response, frame.len(), cached),
            Err(_) => {
                self.reason = "reply_parse_failed";
                self.sent = "received_frame";
            }
        }
    }

    pub fn reply_parsed(&mut self, response: &ResolveResponse, bytes: usize, cached: bool) {
        self.playback.resolved(
            &self.request,
            response,
            super::ResolveDelivery {
                cached,
                retried: self.retried,
                bytes,
            },
            SystemTime::now(),
            self.console,
        );
        self.finished = true;
        if response.action != "resolved" {
            self.playback.close(
                &self.request.id,
                "resolve_fallback",
                SystemTime::now(),
                self.console,
            );
        }
    }
}

impl Drop for ResolveTrace<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.console.log_write(Component::Ipc, &format!(
            "resolve failed req={} kind=resolve host={} status=unknown elapsed_ms={} bytes=0 retry={} sent={} reason={}",
            token(&self.request.id), host(&self.request.url), self.started.elapsed().as_millis(), self.retried, self.sent, self.reason,
        ));
        self.playback.close(
            &self.request.id,
            "resolve_error",
            SystemTime::now(),
            self.console,
        );
    }
}
