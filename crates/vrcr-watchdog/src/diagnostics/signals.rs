use super::FailureContext;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaybackSignals {
    pub player: &'static str,
    pub gateway_wrapped: bool,
    pub relay_contacted: bool,
    pub audio_missing: bool,
    pub stall_reason: Option<&'static str>,
}

pub fn relay_stage(context: &FailureContext) -> &'static str {
    if !context.relay_contacted {
        return "no_request";
    }
    if context.relay_inflight > 0 {
        return "inflight";
    }
    match context.relay_failure.as_deref() {
        Some("upstream_timeout" | "connect_timeout" | "manifest_deadline") => "headers_timeout",
        Some(
            "body_idle_timeout"
            | "body_write_timeout"
            | "upstream_short_body"
            | "upstream_body_error"
            | "client_disconnect",
        ) => "body_stalled",
        Some(_) => "upstream_error",
        None if context.upstream_status >= 400 => "upstream_error",
        None if context.relay_requests > 0 => "served",
        None => "no_request",
    }
}

pub fn apply_signals(context: &mut FailureContext, signals: &PlaybackSignals) {
    if signals.stall_reason == Some("relay_wedged") {
        context.relay_contacted = false;
        context.relay_inflight = 0;
    } else if signals.relay_contacted {
        context.relay_contacted = true;
    }
    context.relay_stage = if !context.relay_contacted && !signals.gateway_wrapped {
        "direct"
    } else {
        relay_stage(context)
    }
    .to_owned();
}

pub fn split_player_error(value: &str) -> (String, Option<String>) {
    let parsed = player_error(value);
    match parsed.split_once(",code=") {
        Some((name, code)) => (name.to_owned(), Some(code.to_owned())),
        None => (parsed, None),
    }
}

pub fn labeled_error(label: &str, value: &str) -> String {
    with_code(label, &value.to_ascii_lowercase())
}

fn with_code(name: &str, lower: &str) -> String {
    for marker in [
        "errorcode:",
        "errorcode=",
        "error code:",
        "code=",
        "windowsvideomedia error",
    ] {
        if let Some((_, tail)) = lower.split_once(marker) {
            let code: String = tail
                .trim_start()
                .chars()
                .take_while(|character| {
                    character.is_ascii_hexdigit() || *character == 'x' || *character == '-'
                })
                .take(12)
                .collect();
            if !code.is_empty() {
                return format!("{name},code={code}");
            }
        }
    }
    name.to_owned()
}

pub fn player_error(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    let label = lower.split(',').next().unwrap_or_default();
    let name = if !label.is_empty()
        && label.len() <= 48
        && label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        label
    } else if lower.contains("loading failed") || lower.contains("loading_failed") {
        "loading_failed"
    } else if lower.contains("silent_stall") {
        "silent_stall"
    } else if lower.contains("decode") {
        "decode_failed"
    } else {
        "player_error"
    };
    with_code(name, &lower)
}
