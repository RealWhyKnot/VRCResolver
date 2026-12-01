use super::*;

impl<M: Mesh> Ipc<M> {
    pub(super) fn route_by_player_history(&self, req: &mut ResolveRequest) {
        let Some(hint) = self.hint.as_deref() else {
            return;
        };
        if self.is_first_party_playback(&req.url) {
            return;
        }
        let Some(player) = req.player else {
            return;
        };
        let format_arg = req.vrchat_format_arg.as_deref();
        let delivery_id = req
            .correlation_id
            .as_deref()
            .filter(|correlation| !correlation.is_empty())
            .unwrap_or(&req.id);
        hint.note_request(&req.url, player, format_arg, delivery_id);
        if player != Player::AvPro || !hint.prefers_unity_for(&req.url, format_arg) {
            return;
        }
        profile::apply_default_quality_cap(req);
        if profile::route_as_unity(req) {
            self.ux.log_write(
                Component::Ipc,
                &format!(
                    "requesting a Unity-compatible stream id={} host={} reason=player_rejected_hls",
                    req.id,
                    bare_host(&req.url)
                ),
            );
        }
    }
}
