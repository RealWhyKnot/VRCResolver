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
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("rtmp://") || lower.starts_with("rtmps://") {
        return false;
    }
    let path = lower.split('?').next().unwrap_or_default();
    !(path.ends_with(".flv") || path.ends_with(".f4v"))
}

pub(crate) fn ends_with_ignore_case(text: &str, suffix: &str) -> bool {
    text.len() >= suffix.len()
        && text.is_char_boundary(text.len() - suffix.len())
        && text[text.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}
