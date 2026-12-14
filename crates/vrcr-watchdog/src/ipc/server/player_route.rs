use super::*;

impl<MeshClient: Mesh> Ipc<MeshClient> {
    pub(super) fn route_by_player_history(&self, request: &mut ResolveRequest) {
        let Some(hint) = self.hint.as_deref() else {
            return;
        };
        if self.is_first_party_playback(&request.url) {
            return;
        }
        let Some(player) = request.player else {
            return;
        };
        let format_argument = request.vrchat_format_arg.as_deref();
        let delivery_id = request
            .correlation_id
            .as_deref()
            .filter(|correlation| !correlation.is_empty())
            .unwrap_or(&request.id);
        hint.note_request(&request.url, player, format_argument, delivery_id);
        if player != Player::AvPro || !hint.prefers_unity_for(&request.url, format_argument) {
            return;
        }
        profile::apply_default_quality_cap(request);
        if profile::route_as_unity(request) {
            self.console.log_write(
                Component::Ipc,
                &format!(
                    "requesting a Unity-compatible stream id={} host={} reason=player_rejected_hls",
                    request.id,
                    bare_host(&request.url)
                ),
            );
        }
    }
}
