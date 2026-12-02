use std::borrow::Cow;

use crate::wire::{DEFAULT_MAX_HEIGHT, Player, ResolveRequest};

const HEIGHT_CAP_NEEDLE: &[u8] = b"height<=";
const UNITY_PROTOCOL_PIN: &[u8] = b"[protocol^=http";
const VRCHAT_SELECTOR_PREFIX: &[u8] = b"(mp4/best)[height<=?";
const VRCHAT_SELECTOR_FLOOR: &[u8] = b"[height>=?64][width>=?64]";

struct Cap {
    value_start: usize,
    value_end: usize,
    value: Option<i32>,
}

fn caps(format_argument: &str) -> impl Iterator<Item = Cap> + '_ {
    let bytes = format_argument.as_bytes();
    let mut from = 0;
    std::iter::from_fn(move || {
        let index = find_ignore_case(bytes, HEIGHT_CAP_NEEDLE, from)?;
        let mut value_start = index + HEIGHT_CAP_NEEDLE.len();
        if bytes.get(value_start) == Some(&b'?') {
            value_start += 1;
        }
        let value_end = value_start
            + bytes[value_start..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
        from = if value_end > value_start {
            value_end
        } else {
            index + HEIGHT_CAP_NEEDLE.len()
        };
        let value = format_argument[value_start..value_end].parse::<i32>().ok();
        Some(Cap {
            value_start,
            value_end,
            value,
        })
    })
}

fn find_ignore_case(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= hay.len() || needle.len() > hay.len() - from {
        return None;
    }
    (from..=hay.len() - needle.len())
        .find(|&index| hay[index..index + needle.len()].eq_ignore_ascii_case(needle))
}

pub fn height_cap(format_argument: Option<&str>) -> Option<i32> {
    caps(format_argument?).find_map(|cap| cap.value.filter(|number| *number > 0))
}

pub fn infer_player(format_argument: Option<&str>) -> Player {
    if let Some(player) = format_argument.and_then(vrchat_player) {
        return player;
    }
    if height_cap(format_argument) == Some(720) {
        Player::Unity
    } else {
        Player::AvPro
    }
}

fn vrchat_player(format_argument: &str) -> Option<Player> {
    let bytes = format_argument.as_bytes();
    if find_ignore_case(bytes, UNITY_PROTOCOL_PIN, 0).is_some() {
        return Some(Player::Unity);
    }
    let prefix = bytes.get(..VRCHAT_SELECTOR_PREFIX.len())?;
    (prefix.eq_ignore_ascii_case(VRCHAT_SELECTOR_PREFIX)
        && find_ignore_case(bytes, VRCHAT_SELECTOR_FLOOR, 0).is_some())
    .then_some(Player::AvPro)
}

pub fn dash_f_value(arguments: &[String]) -> Option<&str> {
    arguments.iter().enumerate().find_map(|(index, word)| {
        if word == "-f" || word == "--format" {
            return arguments
                .get(index + 1)
                .map(String::as_str)
                .filter(|value| !value.is_empty());
        }
        word.strip_prefix("--format=")
            .filter(|value| !value.is_empty())
    })
}

pub fn wrapper_request(
    id: String,
    url: &str,
    player: Player,
    format_argument: Option<&str>,
    skip_native_hint: bool,
) -> ResolveRequest {
    ResolveRequest {
        max_height: height_cap(format_argument),
        vrchat_format_arg: format_argument.map(str::to_owned),
        skip_native_hint: skip_native_hint.then_some(true),
        ..ResolveRequest::for_player(id, url.to_owned(), player)
    }
}

pub fn new_request_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub fn route_as_unity(request: &mut ResolveRequest) -> bool {
    if request.player == Some(Player::Unity) {
        return false;
    }
    let unity = ResolveRequest::for_player(String::new(), String::new(), Player::Unity);
    request.player = unity.player;
    if request.accept_protocols.is_some() {
        request.accept_protocols = unity.accept_protocols;
    }
    if request.accept_codecs.is_some() {
        request.accept_codecs = unity.accept_codecs;
    }
    if request.max_audio_channels.is_some() {
        request.max_audio_channels = unity.max_audio_channels;
    }
    true
}

pub fn apply_default_quality_cap(request: &mut ResolveRequest) -> bool {
    if request.player != Some(Player::AvPro) {
        return false;
    }
    let capped = match request.max_height {
        Some(height) if height > 0 => height.min(DEFAULT_MAX_HEIGHT),
        _ => DEFAULT_MAX_HEIGHT,
    };
    let mut changed = request.max_height != Some(capped);
    request.max_height = Some(capped);
    if let Some(argument) = request.vrchat_format_arg.as_deref()
        && let Cow::Owned(rewritten) = cap_height_in(argument, capped)
    {
        request.vrchat_format_arg = Some(rewritten);
        changed = true;
    }
    changed
}

pub fn cap_height_in(format_argument: &str, cap: i32) -> Cow<'_, str> {
    if cap <= 0 {
        return Cow::Borrowed(format_argument);
    }
    let mut output: Option<String> = None;
    let mut copied = 0;
    for filter in caps(format_argument) {
        if filter.value.is_some_and(|height| height > cap) {
            let text = output.get_or_insert_with(|| String::with_capacity(format_argument.len()));
            text.push_str(&format_argument[copied..filter.value_start]);
            text.push_str(&cap.to_string());
            copied = filter.value_end;
        }
    }
    match output {
        Some(mut text) => {
            text.push_str(&format_argument[copied..]);
            Cow::Owned(text)
        }
        None => Cow::Borrowed(format_argument),
    }
}
