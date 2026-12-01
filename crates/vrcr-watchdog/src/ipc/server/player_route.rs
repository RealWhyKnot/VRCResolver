use super::*;

impl<M: Mesh> Ipc<M> {
    pub(super) fn route_by_player_history(&self, req: &mut ResolveRequest) {
        let Some(hint) = self.hint.as_deref() else {
            return;
        };
        if self.is_first_party_playback(&req.url) {
            return;
        }
        let host = bare_host(&req.url);
        if req.player == Some(Player::AvPro)
            && hint.prefers_unity(&req.url)
            && profile::route_as_unity(req)
        {
            self.ux.log_write(
                Component::Ipc,
                &format!(
                    "requesting a Unity-compatible stream id={} host={host} reason=player_rejected_hls",
                    req.id
                ),
            );
        }
    }
}
