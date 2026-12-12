use std::net::IpAddr;

use url::{Host, Url};

pub fn is_blocked(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => {
            let [first, second, ..] = v4.octets();
            first == 0
                || v4.is_multicast()
                || v4.is_broadcast()
                || first == 10
                || (first == 100 && (64..=127).contains(&second))
                || first == 127
                || (first == 169 && second == 254)
                || (first == 172 && (16..=31).contains(&second))
                || (first == 192 && second == 168)
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return true;
            }
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked(IpAddr::V4(mapped));
            }
            let [first, second, ..] = v6.octets();
            (first & 0xFE) == 0xFC || (first == 0xFE && (second & 0xC0) == 0x80)
        }
    }
}

pub fn is_safe_to_emit(url: Option<&str>) -> bool {
    let Some(url) = url.filter(|url| !url.trim().is_empty()) else {
        return false;
    };
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    match parsed.host() {
        None => false,
        Some(Host::Ipv4(v4)) => !is_blocked(IpAddr::V4(v4)),
        Some(Host::Ipv6(v6)) => !is_blocked(IpAddr::V6(v6)),
        Some(Host::Domain(detail)) => {
            !detail.is_empty()
                && !detail.eq_ignore_ascii_case("localhost")
                && !ends_with_ignore_case(detail, ".localhost")
        }
    }
}

pub fn is_avpro_compatible_url(url: &str) -> bool {
    if url.is_empty() {
        return false;
    }
    if starts_with_ignore_case(url, "rtmp://") || starts_with_ignore_case(url, "rtmps://") {
        return false;
    }
    let path = url.split('?').next().unwrap_or_default();
    !(ends_with_ignore_case(path, ".flv") || ends_with_ignore_case(path, ".f4v"))
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.is_char_boundary(prefix.len())
        && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}

pub(crate) fn ends_with_ignore_case(text: &str, suffix: &str) -> bool {
    text.len() >= suffix.len()
        && text.is_char_boundary(text.len() - suffix.len())
        && text[text.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

pub fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    let needle_bytes = needle.as_bytes();
    let Some(&first) = needle_bytes.first() else {
        return true;
    };
    let haystack_bytes = haystack.as_bytes();
    if haystack_bytes.len() < needle_bytes.len() {
        return false;
    }
    let lower = first.to_ascii_lowercase();
    let upper = first.to_ascii_uppercase();
    let mut offset = 0;
    while let Some(found) = if lower == upper {
        memchr::memchr(lower, &haystack_bytes[offset..])
    } else {
        memchr::memchr2(lower, upper, &haystack_bytes[offset..])
    } {
        let start = offset + found;
        let end = start + needle_bytes.len();
        if end > haystack_bytes.len() {
            return false;
        }
        if haystack_bytes[start..end].eq_ignore_ascii_case(needle_bytes) {
            return true;
        }
        offset = start + 1;
    }
    false
}
