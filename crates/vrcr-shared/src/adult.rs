use url::Url;

pub const ADULT_HOSTS: [&str; 1] = ["fansly.com"];

pub fn is_adult_host(host: &str) -> bool {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return false;
    }
    ADULT_HOSTS.iter().any(|domain| {
        trimmed.eq_ignore_ascii_case(domain)
            || (trimmed.len() > domain.len()
                && trimmed.as_bytes()[trimmed.len() - domain.len() - 1] == b'.'
                && trimmed.as_bytes()[trimmed.len() - domain.len()..]
                    .eq_ignore_ascii_case(domain.as_bytes()))
    })
}

pub fn is_adult_url(raw: &str) -> bool {
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return false;
    };
    parsed.host_str().is_some_and(is_adult_host)
}
