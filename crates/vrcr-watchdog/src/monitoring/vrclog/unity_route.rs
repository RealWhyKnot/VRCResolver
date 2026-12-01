use super::*;

fn is_room_change(line: &str) -> bool {
    line.contains("[Behaviour] OnLeftRoom") || line.contains("[Behaviour] Entering Room:")
}

impl VrcLogMonitor {
    pub(super) fn forget_player_routes(&self, line: &str) {
        if !is_room_change(line) {
            return;
        }
        let cleared = self
            .deps
            .og_hint
            .as_ref()
            .map_or(0, |hint| hint.forget_unity_routes());
        if cleared > 0 {
            self.deps.log.line(&format!(
                "[vrclog] room changed, Unity routes cleared count={cleared}"
            ));
        }
    }
}
