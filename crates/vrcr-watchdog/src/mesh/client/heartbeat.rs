use super::*;

impl Inner {
    pub(super) async fn heartbeat(self: Arc<Self>, link: Arc<Link>) {
        loop {
            sleep(self.config.heartbeat).await;
            if !link.is_open() {
                return;
            }
            let sent_at = Self::now();
            let is_v5 = lock(&self.server).is_v5;
            let ping_outcome = if is_v5
                && let Ok(bytes) = frames::encode_msgpack_control(
                    &serde_json::json!({"action": wire::action::PING}),
                ) {
                self.send_binary(&link, bytes).await
            } else {
                self.send_text(&link, frames::PING_FRAME.to_owned()).await
            };
            if ping_outcome.is_err() {
                link.abort();
                return;
            }
            sleep(self.config.pong_deadline).await;
            let last_pong = *lock(&self.last_pong);
            let Some(pong) = last_pong.filter(|instant| *instant >= sent_at) else {
                link.abort();
                return;
            };
            self.stats.performance.record_mesh_rtt(pong - sent_at);
        }
    }

    pub(super) fn probe_if_quiet(self: &Arc<Self>, link: &Arc<Link>, quiet_since: Instant) {
        if lock(&self.last_inbound).is_some_and(|instant| instant >= quiet_since) || link.is_down()
        {
            return;
        }
        if link.probing.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut last = lock(&link.last_probe);
            if last.is_some_and(|instant| instant >= quiet_since) {
                link.probing.store(false, Ordering::SeqCst);
                return;
            }
            *last = Some(Self::now());
        }
        tokio::spawn(Arc::clone(self).probe_link(Arc::clone(link)));
    }

    pub(super) async fn probe_link(self: Arc<Self>, link: Arc<Link>) {
        let probe_at = Self::now();
        let is_v5 = lock(&self.server).is_v5;
        let outcome = if is_v5
            && let Ok(bytes) =
                frames::encode_msgpack_control(&serde_json::json!({"action": wire::action::PING}))
        {
            self.send_binary(&link, bytes).await
        } else {
            self.send_text(&link, frames::PING_FRAME.to_owned()).await
        };
        match outcome {
            Err(_) => link.abort(),
            Ok(false) => {}
            Ok(true) => {
                tokio::select! {
                    () = sleep(self.config.stall_pong_deadline) => {}
                    () = link.wait_down() => {}
                }
                let answered = lock(&self.last_inbound).is_some_and(|instant| instant >= probe_at);
                if !link.is_down() && !answered {
                    self.log.line(&format!(
                        "[mesh] no answer to a ping within {}s while a resolve waited; dropping the connection to reconnect",
                        secs(self.config.stall_pong_deadline)
                    ));
                    link.abort();
                }
            }
        }
        link.probing.store(false, Ordering::SeqCst);
    }
}
