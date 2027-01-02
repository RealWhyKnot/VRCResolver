use url::Url;

pub fn public_message(value: &str) -> String {
    let plain = console_sentence(value);
    crate::console::truncate_pad(&plain, plain.len().min(200))
}

pub fn console_sentence(value: &str) -> String {
    let mut plain = String::new();
    let mut chars = value.chars().peekable();
    while let Some(character) = chars.next() {
        if matches!(character, '\u{1b}' | '\u{9b}' | '\u{9d}') {
            let introducer = match character {
                '\u{9b}' => Some('['),
                '\u{9d}' => Some(']'),
                _ => {
                    while chars.peek() == Some(&'\u{1b}') {
                        chars.next();
                    }
                    chars.next()
                }
            };
            match introducer {
                Some('[') => {
                    for part in chars.by_ref() {
                        if ('@'..='~').contains(&part) {
                            break;
                        }
                    }
                }
                Some(']' | 'P' | '^' | '_') => {
                    while let Some(part) = chars.next() {
                        if matches!(part, '\u{7}' | '\u{9c}') {
                            break;
                        }
                        if part == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(' '..='/') => {
                    for part in chars.by_ref() {
                        if ('0'..='~').contains(&part) {
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if character.is_whitespace() {
            plain.push(' ');
        } else if character.is_ascii() && !character.is_control() {
            plain.push(character);
        }
    }
    let redacted = redact_message_urls(&plain);
    redacted.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn playback_reason(value: &str) -> String {
    let clean = public_message(value);
    let token: String = clean
        .chars()
        .filter(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || *character == '_'
        })
        .take(96)
        .collect();
    if token.is_empty() {
        "unknown".to_owned()
    } else {
        token
    }
}

pub fn sanitize_for_console(value: &str, max_len: usize) -> String {
    let mut output = String::with_capacity(value.len().min(max_len.max(1)) + 3);
    write_sanitized_for_console(&mut output, value, max_len);
    output
}

pub(crate) fn write_sanitized_for_console(output: &mut String, value: &str, max_len: usize) {
    let redacted = redact_message_urls(value);
    let value = redacted.as_ref();
    let max_len = max_len.max(1);
    if value.is_ascii() && value.len() <= max_len {
        let has_control = value.bytes().any(|byte| byte < 0x20 || byte == 0x7F);
        if !has_control {
            output.push_str(value);
            return;
        }
        for byte in value.bytes() {
            if byte < 0x20 || byte == 0x7F {
                output.push('?');
            } else {
                output.push(char::from(byte));
            }
        }
        return;
    }
    let mut chars = value.chars();
    for character in chars.by_ref().take(max_len) {
        let control = character.is_control() || matches!(character, '\u{2028}' | '\u{2029}');
        output.push(if control { '?' } else { character });
    }
    if chars.next().is_some() {
        output.push_str("...");
    }
}

fn find_url_scheme(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut offset = 0;
    while let Some(found) = memchr::memchr(b':', &bytes[offset..]) {
        let colon = offset + found;
        if bytes.get(colon + 1..colon + 3) == Some(b"//") {
            for scheme in [b"https".as_slice(), b"http", b"wss", b"ws"] {
                if let Some(start) = colon.checked_sub(scheme.len())
                    && bytes[start..colon].eq_ignore_ascii_case(scheme)
                {
                    return Some(start);
                }
            }
        }
        offset = colon + 1;
    }
    None
}

fn redact_message_urls(value: &str) -> std::borrow::Cow<'_, str> {
    let Some(mut start) = find_url_scheme(value) else {
        return std::borrow::Cow::Borrowed(value);
    };
    let mut remaining = value;
    let mut output = String::with_capacity(value.len());
    loop {
        output.push_str(&remaining[..start]);
        let url = &remaining[start..];
        let end = url
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '"' | '\'' | '<' | '>')
            })
            .unwrap_or(url.len());
        output.push_str(&redact_url(&url[..end]));
        remaining = &url[end..];
        let Some(next) = find_url_scheme(remaining) else {
            break;
        };
        start = next;
    }
    output.push_str(remaining);
    std::borrow::Cow::Owned(output)
}

pub fn sanitize(value: &str) -> String {
    sanitize_for_console(value, 120)
}

pub fn redact_url(url: &str) -> String {
    if url.is_empty() {
        return String::new();
    }
    Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_owned))
        .unwrap_or_else(|| "?".to_owned())
}

pub fn bare_host(url: &str) -> String {
    match Url::parse(url) {
        Ok(url) => {
            let host = url.host_str().unwrap_or_default();
            match host.get(..4) {
                Some(part) if part.eq_ignore_ascii_case("www.") => host[4..].to_owned(),
                _ => host.to_owned(),
            }
        }
        Err(_) => "?".to_owned(),
    }
}

pub fn iso8601_utc(at: std::time::SystemTime) -> String {
    let since = at.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let ticks = since.subsec_nanos() / 100;
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let remainder = secs % 86_400;
    let (year, minutes, days) = civil_from_days(days);
    format!(
        "{year:04}-{minutes:02}-{days:02}T{:02}:{:02}:{:02}.{ticks:07}Z",
        remainder / 3600,
        (remainder % 3600) / 60,
        remainder % 60
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcStamp {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u64,
    pub minute: u64,
    pub second: u64,
    pub millis: u32,
}

impl UtcStamp {
    pub fn at(at: std::time::SystemTime) -> UtcStamp {
        let since = at.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let secs = since.as_secs();
        let remainder = secs % 86_400;
        let (year, month, day) = civil_from_days(i64::try_from(secs / 86_400).unwrap_or(0));
        UtcStamp {
            year,
            month,
            day,
            hour: remainder / 3600,
            minute: (remainder % 3600) / 60,
            second: remainder % 60,
            millis: since.subsec_millis(),
        }
    }

    pub fn log_prefix(&self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.millis
        )
    }

    pub fn file_stamp(&self) -> String {
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.millis
        )
    }
}

fn civil_from_days(number: i64) -> (i64, u32, u32) {
    let number = number + 719_468;
    let era = number.div_euclid(146_097);
    let day_of_era = number.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let days = u32::try_from(day_of_year - (153 * month_index + 2) / 5 + 1).unwrap_or(1);
    let minutes = u32::try_from(if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    })
    .unwrap_or(1);
    let year = year_of_era + era * 400 + i64::from(minutes <= 2);
    (year, minutes, days)
}

pub fn parse_iso8601_utc(text: &str) -> Option<std::time::SystemTime> {
    let text = text.trim();
    let bytes = text.as_bytes();
    if bytes.len() < 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let parse_number = |range: std::ops::Range<usize>| -> Option<i64> {
        let text = text.get(range)?;
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse().ok())?
    };
    let (year, month, day) = (
        parse_number(0..4)?,
        parse_number(5..7)?,
        parse_number(8..10)?,
    );
    let (hour, minute, second) = (
        parse_number(11..13)?,
        parse_number(14..16)?,
        parse_number(17..19)?,
    );
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &text[19..];
    let mut nanos: u64 = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        for (index, byte) in fraction.bytes().take(digits).enumerate() {
            if index < 9 {
                nanos = nanos * 10 + u64::from(byte - b'0');
            }
        }
        for _ in digits..9 {
            nanos *= 10;
        }
        rest = &fraction[digits..];
    }
    let offset_secs: i64 = match rest.as_bytes() {
        b"" | b"Z" | b"z" => 0,
        [
            sign @ (b'+' | b'-'),
            hour_tens,
            hour_ones,
            b':',
            minute_tens,
            minute_ones,
        ] if hour_tens.is_ascii_digit()
            && hour_ones.is_ascii_digit()
            && minute_tens.is_ascii_digit()
            && minute_ones.is_ascii_digit() =>
        {
            let offset_hours = i64::from((hour_tens - b'0') * 10 + (hour_ones - b'0'));
            let offset_minutes = i64::from((minute_tens - b'0') * 10 + (minute_ones - b'0'));
            if offset_hours > 23 || offset_minutes > 59 {
                return None;
            }
            let number = offset_hours * 3600 + offset_minutes * 60;
            if *sign == b'-' { -number } else { number }
        }
        _ => return None,
    };
    let days = days_from_civil(year, u32::try_from(month).ok()?, u32::try_from(day).ok()?);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs;
    let secs = u64::try_from(secs).ok()?;
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, u32::try_from(nanos).ok()?))
}

fn days_from_civil(year: i64, minutes: u32, days: u32) -> i64 {
    let year = if minutes <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_index = i64::from(if minutes > 2 {
        minutes - 3
    } else {
        minutes + 9
    });
    let day_of_year = (153 * month_index + 2) / 5 + i64::from(days) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}
