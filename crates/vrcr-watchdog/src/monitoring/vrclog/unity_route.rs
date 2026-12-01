use super::*;

pub(super) fn is_room_change(line: &str) -> bool {
    line.contains("[Behaviour] OnLeftRoom") || line.contains("[Behaviour] Entering Room:")
}

impl VrcLogMonitor {
    pub(super) fn forget_player_routes(&self) {
        let cleared = self
            .dependencies
            .og_hint
            .as_ref()
            .map_or(0, |hint| hint.forget_unity_routes());
        if cleared > 0 {
            self.dependencies.log.line(&format!(
                "[vrclog] room changed, Unity routes cleared count={cleared}"
            ));
        }
    }
}
