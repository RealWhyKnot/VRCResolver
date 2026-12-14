use std::borrow::Cow;
use std::collections::BTreeMap;

use url::{Position, Url, form_urlencoded};
use vrcr_shared::base64_url;

const ROUTE: &str = "/proxy/hls/";
const QUERY_ARCHIVE: &str = "!vrcr-query";

const MAX_VARIABLE_CONTEXT_BYTES: usize = 4096;

pub(super) type Variables = BTreeMap<String, String>;

pub(super) fn encode_variables(variables: &Variables) -> String {
    if variables.is_empty() {
        return String::new();
    }
    serde_json::to_string(variables)
        .ok()
        .filter(|encoded| encoded.len() <= MAX_VARIABLE_CONTEXT_BYTES)
        .map_or_else(String::new, |encoded| base64_url::encode(&encoded))
}

pub(super) fn inherited_variables(path: &str) -> Variables {
    route(path)
        .and_then(|route| route.split_once('/'))
        .and_then(|(binding, _)| binding.split_once('~'))
        .and_then(|(_, context)| {
            if context.len() > MAX_VARIABLE_CONTEXT_BYTES.div_ceil(3) * 4 {
                return None;
            }
            let decoded = base64_url::decode(context)?;
            if decoded.len() > MAX_VARIABLE_CONTEXT_BYTES {
                return None;
            }
            serde_json::from_str(&decoded).ok()
        })
        .unwrap_or_default()
}

pub(super) fn bound_path(play: &str, url: &Url, variables: &str) -> String {
    let resource = &url[Position::BeforePath..];
    let target = resource
        .split_once('#')
        .map_or(resource, |(target, _)| target);
    let signed = target
        .split_once('?')
        .filter(|(_, query)| needs_archive(query));
    let mut binding = base64_url::encode(&url.origin().ascii_serialization());
    if let Some((_, query)) = signed {
        binding.push('.');
        binding.push_str(&super::manifest::target_namespace(query));
    }
    if !variables.is_empty() {
        binding.push('~');
        binding.push_str(variables);
    }
    let Some((path, query)) = signed else {
        return format!("/play/{play}{ROUTE}{binding}{resource}");
    };
    let archive = base64_url::encode(query);
    let fragment = &resource[target.len()..];
    format!("/play/{play}{ROUTE}{binding}{path}?{query}&{QUERY_ARCHIVE}={archive}{fragment}")
}

fn needs_archive(query: &str) -> bool {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form_urlencoded::parse(query.as_bytes()))
        .finish()
        != query
}

pub(super) fn route(path: &str) -> Option<&str> {
    let (_, path) = path.strip_prefix("/play/")?.split_once('/')?;
    path.strip_prefix(ROUTE.trim_start_matches('/'))
}

pub(super) fn bound_target(route: &str, query: &str) -> Option<Url> {
    let (binding, path) = route.split_once('/')?;
    let binding = binding
        .split_once('~')
        .map_or(binding, |(binding, _)| binding);
    let (origin, digest) = binding
        .split_once('.')
        .map_or((binding, None), |(origin, digest)| (origin, Some(digest)));
    let mut url = Url::parse(&base64_url::decode(origin)?).ok()?;
    url.set_path(&format!("/{path}"));
    let query = query.strip_prefix('?');
    let query = query.map(|query| {
        digest.map_or(Cow::Borrowed(query), |digest| {
            restore_archive(query, digest)
        })
    });
    url.set_query(query.as_deref());
    Some(url)
}

fn restore_archive<'query>(query: &'query str, digest: &str) -> Cow<'query, str> {
    let mut fields: Vec<_> = query.split('&').collect();
    let archived = fields.iter().enumerate().rev().find_map(|(index, field)| {
        let (name, value) = form_urlencoded::parse(field.as_bytes()).next()?;
        if name != QUERY_ARCHIVE {
            return None;
        }
        let original = base64_url::decode(&value)?;
        (super::manifest::target_namespace(&original) == digest).then_some((index, original))
    });
    let Some((index, original)) = archived else {
        return Cow::Borrowed(query);
    };
    fields.remove(index);
    let requested = fields.join("&");
    if original == requested {
        return Cow::Owned(requested);
    }
    Cow::Owned(restore_query(&original, &requested))
}

fn restore_query(original: &str, requested: &str) -> String {
    let archived = original
        .split('&')
        .filter(|field| directive(field).is_none());
    let mut remaining = archived.clone().filter(|field| !field.is_empty()).count();
    let mut archived = archived.peekable();
    let mut fields = Vec::new();
    let directives: BTreeMap<_, _> = original
        .split('&')
        .filter_map(|field| Some((directive(field)?, field)))
        .collect();
    for actual in requested.split('&').filter(|field| !field.is_empty()) {
        if let Some(name) = directive(actual) {
            if remaining == 0 {
                fields.extend(archived.by_ref());
            }
            let restored = directives
                .get(name)
                .copied()
                .filter(|field| same_pair(field, actual));
            fields.push(restored.unwrap_or(actual));
            continue;
        }
        while archived.next_if(|field| field.is_empty()).is_some() {
            fields.push("");
        }
        let Some(field) = archived.next() else {
            return requested.to_owned();
        };
        remaining -= 1;
        if same_pair(field, actual) {
            fields.push(field);
        } else {
            fields.push(actual);
        }
    }
    if remaining != 0 {
        return requested.to_owned();
    }
    fields.extend(archived);
    fields.join("&")
}

fn same_pair(left: &str, right: &str) -> bool {
    form_urlencoded::parse(left.as_bytes()).eq(form_urlencoded::parse(right.as_bytes()))
}

pub(super) fn directive(field: &str) -> Option<&'static str> {
    let key = field.split_once('=').map_or(field, |(key, _)| key);
    if !key.contains('_') && !key.contains('%') {
        return None;
    }
    match form_urlencoded::parse(key.as_bytes()).next()?.0.as_ref() {
        "_HLS_msn" => Some("_HLS_msn"),
        "_HLS_part" => Some("_HLS_part"),
        "_HLS_skip" => Some("_HLS_skip"),
        _ => None,
    }
}
