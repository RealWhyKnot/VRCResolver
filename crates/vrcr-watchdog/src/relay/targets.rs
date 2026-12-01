use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use url::Url;
use vrcr_shared::base64_url;
use vrcr_shared::first_party::FirstPartyPolicy;

use super::{hls, security};

const RELATIVE_BASE_SOFT_CAP: usize = 256;
const RELATIVE_BASE_HARD_CAP: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Target,
    Relative,
}

impl TargetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TargetKind::Target => "target",
            TargetKind::Relative => "relative",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayTarget {
    pub url: String,
    pub kind: TargetKind,
}

#[derive(Default)]
pub struct TargetResolver {
    bases: Mutex<Bases>,
}

#[derive(Default)]
struct Bases {
    by_prefix: HashMap<String, (String, String)>,
    order: VecDeque<String>,
}

impl TargetResolver {
    pub fn new() -> TargetResolver {
        TargetResolver::default()
    }

    pub fn resolve(
        &self,
        policy: &FirstPartyPolicy,
        path: &str,
        query: &str,
        target_parameter: Option<&str>,
    ) -> Option<RelayTarget> {
        if let Some(bound) = hls::route(path) {
            let mut url = hls::bound_target(bound, query)?;
            deduplicate_hls_directives(&mut url);
            return Some(RelayTarget {
                url: url.to_string(),
                kind: TargetKind::Target,
            });
        }
        if let Some(parameter) = target_parameter.filter(|part| !part.is_empty()) {
            let mut url = base64_url::decode(parameter).unwrap_or_default();
            if let Ok(mut parsed) = Url::parse(&url) {
                forward_hls_directives(&mut parsed, query);
                url = parsed.to_string();
            }
            if let Ok(parsed) = security::check_target_url(policy, &url) {
                self.save_base(path, &parsed);
            }
            return Some(RelayTarget {
                url,
                kind: TargetKind::Target,
            });
        }
        let (prefix, base) = self.best_base(path)?;
        let url = resolve_relative_target(path, query, &prefix, &base)?;
        Some(RelayTarget {
            url,
            kind: TargetKind::Relative,
        })
    }

    pub fn remembered(&self) -> usize {
        self.bases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .by_prefix
            .len()
    }

    fn save_base(&self, local_path: &str, target: &Url) {
        let Ok(base) = target.join(".") else {
            return;
        };
        let prefix = local_prefix_for_path(local_path);
        let key = prefix.to_ascii_lowercase();
        let mut bases = self
            .bases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if bases.by_prefix.contains_key(&key) {
            return;
        }
        bases.order.push_back(key.clone());
        bases.by_prefix.insert(key, (prefix, base.to_string()));
        while bases.by_prefix.len() > RELATIVE_BASE_HARD_CAP {
            let Some(old) = bases.order.pop_front() else {
                break;
            };
            if bases.by_prefix.len() <= RELATIVE_BASE_SOFT_CAP {
                break;
            }
            bases.by_prefix.remove(&old);
        }
        drop(bases);
    }

    fn best_base(&self, path: &str) -> Option<(String, String)> {
        let bases = self
            .bases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        bases
            .by_prefix
            .values()
            .filter(|(prefix, _)| starts_with_ignore_case(path, prefix))
            .max_by_key(|(prefix, _)| prefix.len())
            .cloned()
    }
}

fn forward_hls_directives(url: &mut Url, query: &str) {
    let directives: Vec<_> = query
        .trim_start_matches('?')
        .split('&')
        .filter(|field| hls::directive(field).is_some())
        .collect();
    if directives.is_empty() {
        return;
    }
    let mut fields: Vec<_> = url
        .query()
        .into_iter()
        .flat_map(|query| query.split('&'))
        .filter(|field| {
            hls::directive(field).is_none_or(|name| {
                !directives
                    .iter()
                    .any(|new| hls::directive(new) == Some(name))
            })
        })
        .collect();
    fields.extend(directives);
    let merged = fields.join("&");
    url.set_query(Some(&merged));
    deduplicate_hls_directives(url);
}

fn deduplicate_hls_directives(url: &mut Url) {
    let Some(query) = url
        .query()
        .filter(|query| query.contains("_HLS_") || query.contains('%'))
    else {
        return;
    };
    let mut seen = HashSet::new();
    let mut fields: Vec<_> = query
        .split('&')
        .rev()
        .filter(|field| hls::directive(field).is_none_or(|name| seen.insert(name)))
        .collect();
    fields.reverse();
    let query = fields.join("&");
    url.set_query(Some(&query));
}

pub fn local_prefix_for_path(path: &str) -> String {
    if !is_play_path(path) || path.eq_ignore_ascii_case("/play") {
        return "/play/".to_owned();
    }
    if path.ends_with('/') {
        return path.to_owned();
    }
    match path.rfind('/') {
        Some(slash) => path[..=slash].to_owned(),
        None => "/play/".to_owned(),
    }
}

pub fn resolve_relative_target(
    local_path: &str,
    query: &str,
    prefix: &str,
    base: &str,
) -> Option<String> {
    if local_path.is_empty() || prefix.is_empty() || !starts_with_ignore_case(local_path, prefix) {
        return None;
    }
    let base = Url::parse(base).ok()?;
    let relative = &local_path[prefix.len()..];
    if relative.is_empty() {
        return None;
    }
    let joined = format!("{relative}{query}");
    base.join(&joined).ok().map(|url| url.to_string())
}

pub fn is_play_path(path: &str) -> bool {
    path.eq_ignore_ascii_case("/play") || starts_with_ignore_case(path, "/play/")
}

pub fn encode_target_parameter(url: &str) -> String {
    base64_url::encode(url)
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.is_char_boundary(prefix.len())
        && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}
