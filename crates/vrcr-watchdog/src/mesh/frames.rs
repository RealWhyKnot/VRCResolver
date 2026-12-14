use std::fmt::Write as _;
use std::time::SystemTime;

use rmpv::Value as MessagePack;
use serde_json::Value;
use tokio::time::Instant;

use vrcr_shared::logutil::{iso8601_utc, sanitize_for_console};
use vrcr_shared::wire::{
    BINARY_MSGPACK_MAGIC, PlaybackFeedbackFrame, ResolveResponse, action, fallback,
};

use super::connect::Probe;
use crate::ipc::MeshResult;

pub const CORRELATION_ID: &str = "correlation_id";

pub const WIRE_DEADLINE_MARGIN_MS: i64 = 500;
pub const PING_FRAME: &str = r#"{"action":"ping"}"#;
pub const PONG_FRAME: &str = r#"{"action":"pong"}"#;

pub fn encode_msgpack_control<Payload: serde::Serialize>(
    frame: &Payload,
) -> Result<Vec<u8>, String> {
    let json_value = serde_json::to_value(frame)
        .map_err(|error| format!("convert control frame to value: {error}"))?;
    let packed = json_to_msgpack(json_value);
    let mut output = Vec::with_capacity(256);
    output.push(BINARY_MSGPACK_MAGIC);
    rmpv::encode::write_value(&mut output, &packed)
        .map_err(|error| format!("encode msgpack control frame: {error}"))?;
    Ok(output)
}

fn json_to_msgpack(value: Value) -> MessagePack {
    match value {
        Value::Null => MessagePack::Nil,
        Value::Bool(flag) => MessagePack::Boolean(flag),
        Value::Number(number) => {
            if let Some(signed) = number.as_i64() {
                MessagePack::from(signed)
            } else if let Some(unsigned) = number.as_u64() {
                MessagePack::from(unsigned)
            } else if let Some(float) = number.as_f64() {
                MessagePack::F64(float)
            } else {
                MessagePack::Nil
            }
        }
        Value::String(text) => MessagePack::from(text),
        Value::Array(items) => MessagePack::Array(items.into_iter().map(json_to_msgpack).collect()),
        Value::Object(entries) => MessagePack::Map(
            entries
                .into_iter()
                .map(|(key, entry)| (MessagePack::from(key), json_to_msgpack(entry)))
                .collect(),
        ),
    }
}

pub fn wire_deadline_for(deadline: Instant, now: Instant) -> i32 {
    let remaining = if deadline >= now {
        i64::try_from((deadline - now).as_millis()).unwrap_or(i64::MAX)
    } else {
        -i64::try_from((now - deadline).as_millis()).unwrap_or(i64::MAX)
    };
    let clamped = remaining
        .saturating_sub(WIRE_DEADLINE_MARGIN_MS)
        .clamp(0, i64::from(i32::MAX));
    i32::try_from(clamped).unwrap_or(i32::MAX)
}

pub fn fallback_result(id: &str, reason: &str) -> MeshResult {
    let frame = ResolveResponse {
        action: action::FALLBACK_NATIVE.to_owned(),
        id: id.to_owned(),
        reason: Some(reason.to_owned()),
        ..Default::default()
    };
    MeshResult {
        frame: serde_json::to_vec(&frame).unwrap_or_default(),
        action: action::FALLBACK_NATIVE.to_owned(),
        reason: Some(reason.to_owned()),
        retry_after_ms: None,
    }
}

pub fn describe_connect_failure(
    host: &str,
    elapsed_ms: u128,
    probe: &Probe,
    cause: Option<&str>,
) -> String {
    let place = format!(
        " after {elapsed_ms} ms during {}{}",
        probe.phase.as_str(),
        probe.timings()
    );
    match cause {
        None => format!("connect to {host} timed out{place}"),
        Some(text) => format!(
            "connect to {host} failed{place}: {}",
            crate::diagnostics::error_kind(text)
        ),
    }
}

pub fn fallback_native_line(id: &str, reason: Option<&str>) -> String {
    let reason = sanitize_for_console(reason.unwrap_or_default(), 64);
    match reason.as_str() {
        fallback::UNITY_UNSUPPORTED_FORMAT => format!(
            "[mesh] fallback_native id={id} reason=unity_unsupported_format (no Unity-playable stream -- try AVPro)"
        ),
        fallback::WARP_DOWN => format!(
            "[mesh] fallback_native id={id} reason=warp_down (server WARP egress unhealthy -- transient, retry shortly or another node)"
        ),
        "" => format!("[mesh] fallback_native id={id} reason=?"),
        text => format!("[mesh] fallback_native id={id} reason={text}"),
    }
}

pub fn string_field<'root>(root: &'root Value, name: &str) -> Option<&'root str> {
    root.get(name).and_then(Value::as_str)
}

pub fn i32_field(root: &Value, name: &str) -> Option<i32> {
    root.get(name)
        .and_then(Value::as_i64)
        .and_then(|count| i32::try_from(count).ok())
}

pub fn playback_quality_line(root: &Value) -> String {
    let mut line = String::from("[mesh] playback quality");
    if let Some(correlation_id) = string_field(root, "correlation_id") {
        line.push_str(" cid=");
        line.push_str(&sanitize_for_console(correlation_id, 32));
    }
    if let Some(height) = i32_field(root, "delivered_height") {
        let _ = write!(line, " delivered={height}p");
    }
    if let Some(height) = i32_field(root, "resolved_height") {
        let _ = write!(line, " resolved={height}p");
    }
    line
}

pub fn resolve_log_line(root: &Value) -> String {
    let message = string_field(root, "message").unwrap_or_default();
    let detail = message.strip_prefix("trying ").map_or_else(
        || format!("reason={}", crate::diagnostics::error_kind(message)),
        |config| format!("phase=trying config={}", crate::diagnostics::token(config)),
    );
    format!(
        "[mesh][resolve_log] id={} level={} {detail}",
        crate::diagnostics::token(string_field(root, "id").unwrap_or_default()),
        crate::diagnostics::token(string_field(root, "level").unwrap_or("info")),
    )
}
#[derive(Clone, Copy)]
pub struct PlaybackFeedback<'text> {
    pub url: &'text str,
    pub kind: &'text str,
    pub ms_since_open: i32,
    pub client_id: &'text str,
    pub correlation_id: Option<&'text str>,
    pub source_url: Option<&'text str>,
    pub timestamp: SystemTime,
    pub delivered_height: Option<i32>,
    pub detail: Option<&'text str>,
    pub context: Option<&'text crate::diagnostics::FailureContext>,
    pub signals: Option<&'text crate::diagnostics::PlaybackSignals>,
}

pub fn playback_feedback_payload(input: PlaybackFeedback<'_>) -> String {
    let PlaybackFeedback {
        url,
        kind,
        ms_since_open,
        client_id,
        correlation_id,
        source_url,
        timestamp,
        delivered_height,
        detail,
        context,
        signals,
    } = input;
    let frame = PlaybackFeedbackFrame {
        action: action::PLAYBACK_FEEDBACK.to_owned(),
        url: url.to_owned(),
        kind: kind.to_owned(),
        timestamp: iso8601_utc(timestamp),
        ms_since_open,
        client_id: client_id.to_owned(),
        correlation_id: correlation_id
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
        source_url: source_url
            .filter(|text| !text.is_empty() && *text != url)
            .map(str::to_owned),
        delivered_height: delivered_height.filter(|height| *height > 0),
        detail: detail
            .filter(|detail| !detail.is_empty())
            .map(str::to_owned),
    };
    let mut value = serde_json::to_value(&frame).unwrap_or_default();
    if let Some(context) = context
        && let Some(fields) = value.as_object_mut()
    {
        fields.insert(
            "request_id".to_owned(),
            Value::String(crate::diagnostics::token(&context.request_id)),
        );
        fields.insert(
            "stream_id".to_owned(),
            Value::String(crate::diagnostics::token(&context.stream_id)),
        );
        fields.insert(
            "playback_id".to_owned(),
            Value::String(crate::diagnostics::token(&context.playback_id)),
        );
        let source = match (context.source.as_str(), context.relay_stage.as_str()) {
            ("client", _) => "client",
            ("server", _) => "server",
            ("network", _) => "network",
            (_, "inflight") => "relay",
            (_, "no_request") => "player",
            _ => "unknown",
        };
        fields.insert(
            "failure_source".to_owned(),
            Value::String(source.to_owned()),
        );
        let (player_error, error_code) =
            crate::diagnostics::split_player_error(detail.unwrap_or("player_error"));
        let error = error_code.as_ref().map_or_else(
            || player_error.clone(),
            |code| format!("{player_error},code={code}"),
        );
        fields.insert("player_error".to_owned(), Value::String(player_error));
        if let Some(code) = error_code {
            fields.insert("error_code".to_owned(), Value::String(code));
        }
        insert_relay_fields(fields, context);
        if let Some(signals) = signals {
            fields.insert(
                "player".to_owned(),
                Value::String(signals.player.to_owned()),
            );
            fields.insert(
                "gateway_wrapped".to_owned(),
                Value::Bool(signals.gateway_wrapped),
            );
            fields.insert(
                "audio_missing".to_owned(),
                Value::Bool(signals.audio_missing),
            );
            if let Some(reason) = signals.stall_reason {
                fields.insert("stall_reason".to_owned(), Value::String(reason.to_owned()));
            }
        }
        fields.insert(
            "detail".to_owned(),
            Value::String(
                (if context.retry_reason.is_empty() {
                    format!(
                        "source={} status={} error={error}",
                        source, context.upstream_status
                    )
                } else {
                    format!(
                        "{} s={} n={} r={}",
                        context.retry_reason,
                        context.upstream_status,
                        context.suppressed_requests,
                        if context.recovery_result.is_empty() {
                            "none"
                        } else {
                            &context.recovery_result
                        }
                    )
                })
                .chars()
                .take(64)
                .collect(),
            ),
        );
    }
    serde_json::to_string(&value).unwrap_or_default()
}

fn insert_relay_fields(
    fields: &mut serde_json::Map<String, Value>,
    context: &crate::diagnostics::FailureContext,
) {
    let stage = if context.relay_stage.is_empty() {
        crate::diagnostics::relay_stage(context)
    } else {
        context.relay_stage.as_str()
    };
    fields.insert(
        "relay_stage".to_owned(),
        Value::String(crate::diagnostics::token(stage)),
    );
    if let Some(failure) = &context.relay_failure {
        fields.insert(
            "relay_failure".to_owned(),
            Value::String(crate::diagnostics::token(failure)),
        );
    }
    fields.insert(
        "relay_contacted".to_owned(),
        Value::Bool(context.relay_contacted),
    );
    for (name, number) in [
        ("upstream_status", u64::from(context.upstream_status)),
        ("player_status", u64::from(context.player_status)),
        ("relay_requests", context.relay_requests),
        ("relay_inflight", context.relay_inflight),
        ("bytes_sent", context.bytes_sent),
    ] {
        fields.insert(name.to_owned(), Value::from(number));
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BinaryFrame {
    Resolved(ResolveResponse),
    FallbackNative(ResolveResponse),
    ResolveLog { id: String, message: String },
    Ping,
    Pong,
    Other(String),
}

pub fn decode_binary(payload: &[u8]) -> Result<BinaryFrame, String> {
    let mut cursor = payload;
    let value =
        rmpv::decode::read_value(&mut cursor).map_err(|error| format!("action peek: {error}"))?;
    let MessagePack::Array(mut items) = value else {
        return Err("action peek: expected a msgpack array".to_owned());
    };
    if items.is_empty() {
        return Err("empty msgpack array (count=0)".to_owned());
    }
    let name = match std::mem::replace(&mut items[0], MessagePack::Nil) {
        MessagePack::Nil => String::new(),
        MessagePack::String(utf8_string) => utf8_string
            .into_str()
            .ok_or_else(|| "action peek: action is not valid utf-8".to_owned())?,
        _ => return Err("action peek: action is not a string".to_owned()),
    };
    match name.as_str() {
        action::RESOLVED => {
            let mut fields = Fields {
                items: &mut items,
                what: "resolved",
            };
            Ok(BinaryFrame::Resolved(ResolveResponse {
                action: name,
                id: fields.text(1)?.unwrap_or_default(),
                url: fields.text(2)?,
                engine: fields.text(3)?,
                config: fields.text(4)?,
                container: fields.text(5)?,
                video_codec: fields.text(6)?,
                audio_codec: fields.text(7)?,
                protocol: fields.text(8)?,
                audio_channels: fields.int32(9)?,
                bytes_estimate: fields.int64(10)?,
                expires_at: fields.text(11)?,
                resolved_height: fields.int32(12)?,
                live: fields.boolean(13)?,
                delivery: fields.text(14)?,
                validated: fields.boolean(15)?,
                public_message: fields.text(16)?,
                ..Default::default()
            }))
        }
        action::FALLBACK_NATIVE => {
            let mut fields = Fields {
                items: &mut items,
                what: "fallback_native",
            };
            let mut response = ResolveResponse {
                action: name,
                id: fields.text(1)?.unwrap_or_default(),
                reason: fields.text(2)?,
                public_message: fields.text(3)?,
                retry_after_ms: fields.int32(4)?,
                url: fields.text(6)?,
                ..Default::default()
            };
            if let Some(correlation_id) = fields.text(5)? {
                response
                    .extra
                    .insert(CORRELATION_ID.to_owned(), Value::String(correlation_id));
            }
            Ok(BinaryFrame::FallbackNative(response))
        }
        action::RESOLVE_LOG => {
            let mut fields = Fields {
                items: &mut items,
                what: "resolve_log",
            };
            Ok(BinaryFrame::ResolveLog {
                id: fields.text(1)?.unwrap_or_default(),
                message: fields.text(2)?.unwrap_or_default(),
            })
        }
        action::PING => Ok(BinaryFrame::Ping),
        action::PONG => Ok(BinaryFrame::Pong),
        _ => Ok(BinaryFrame::Other(name)),
    }
}

struct Fields<'frame> {
    items: &'frame mut [MessagePack],
    what: &'static str,
}

impl Fields<'_> {
    fn text(&mut self, index: usize) -> Result<Option<String>, String> {
        let Some(slot) = self.items.get_mut(index) else {
            return Ok(None);
        };
        match std::mem::replace(slot, MessagePack::Nil) {
            MessagePack::Nil => Ok(None),
            MessagePack::String(utf8_string) => utf8_string.into_str().map(Some).ok_or_else(|| {
                format!(
                    "{} deserialize: field {index} is not valid utf-8",
                    self.what
                )
            }),
            _ => Err(format!(
                "{} deserialize: field {index} is not a string",
                self.what
            )),
        }
    }

    fn boolean(&self, index: usize) -> Result<Option<bool>, String> {
        match self.items.get(index) {
            None | Some(MessagePack::Nil) => Ok(None),
            Some(MessagePack::Boolean(flag)) => Ok(Some(*flag)),
            Some(_) => Err(format!(
                "{} deserialize: field {index} is not a boolean",
                self.what
            )),
        }
    }

    fn int64(&self, index: usize) -> Result<Option<i64>, String> {
        match self.items.get(index) {
            None | Some(MessagePack::Nil) => Ok(None),
            Some(MessagePack::Integer(integer)) => integer
                .as_i64()
                .map(Some)
                .ok_or_else(|| format!("{} deserialize: field {index} is out of range", self.what)),
            Some(_) => Err(format!(
                "{} deserialize: field {index} is not an integer",
                self.what
            )),
        }
    }

    fn int32(&self, index: usize) -> Result<Option<i32>, String> {
        match self.int64(index)? {
            None => Ok(None),
            Some(count) => i32::try_from(count).map(Some).map_err(|error| {
                format!(
                    "{} deserialize: field {index} is out of range: {error}",
                    self.what
                )
            }),
        }
    }
}
