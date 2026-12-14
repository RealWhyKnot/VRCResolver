use std::borrow::Cow;
use std::cell::OnceCell;
use std::sync::LazyLock;

use regex_lite::Regex;
use url::{Url, form_urlencoded};
use vrcr_shared::first_party::FirstPartyPolicy;

use crate::relay::hls;

static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:^|,)([A-Z0-9-]+)=(?:"([^"]*)"|[^,"]*)"#)
        .expect("the HLS attribute pattern is a valid constant")
});
static VARIABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\$([A-Za-z0-9_-]+)\}").expect("the HLS variable pattern is a valid constant")
});

const MAX_VARIABLE_BYTES: usize = 4096;
const MAX_EXPANDED_URI_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub(crate) struct Binding<'binding> {
    pub(crate) base: &'binding Url,
    pub(crate) play: &'binding str,
    pub(crate) player_query: &'binding str,
    pub(crate) parent_variables: &'binding hls::Variables,
}

pub(super) struct PlaylistBinding<'binding> {
    binding: Binding<'binding>,
    variables: hls::Variables,
    variable_bytes: usize,
    serialized: OnceCell<String>,
    serialized_parent: OnceCell<String>,
    pending_variant: bool,
}

impl<'binding> PlaylistBinding<'binding> {
    pub(super) fn new(binding: Binding<'binding>) -> Self {
        Self {
            binding,
            variables: hls::Variables::new(),
            variable_bytes: 0,
            serialized: OnceCell::new(),
            serialized_parent: OnceCell::new(),
            pending_variant: false,
        }
    }

    pub(super) fn bind_line<'line>(
        &mut self,
        policy: &FirstPartyPolicy,
        line: &'line str,
    ) -> Cow<'line, str> {
        let trimmed = line.trim();
        if let Some((tag, attributes)) = trimmed
            .split_once(':')
            .filter(|(tag, _)| tag.starts_with('#'))
        {
            if tag == "#EXT-X-DEFINE" {
                return self
                    .define(attributes)
                    .map_or(Cow::Borrowed(line), Cow::Owned);
            }
            if tag == "#EXT-X-STREAM-INF" {
                self.pending_variant = true;
            }
            let context = match tag {
                "#EXT-X-MEDIA" | "#EXT-X-I-FRAME-STREAM-INF" | "#EXT-X-IMAGE-STREAM-INF" => {
                    self.variable_context()
                }
                "#EXT-X-RENDITION-REPORT" => self
                    .serialized_parent
                    .get_or_init(|| hls::encode_variables(self.binding.parent_variables)),
                _ => "",
            };
            let start = line.find(':').unwrap_or_default() + 1;
            return self.bind_attributes(policy, line, start, attributes, context);
        }
        if trimmed.is_empty() || trimmed.starts_with(['#', '<']) {
            return Cow::Borrowed(line);
        }
        let context = if std::mem::take(&mut self.pending_variant) {
            self.variable_context()
        } else {
            ""
        };
        self.resolve(policy, trimmed, context)
            .map_or(Cow::Borrowed(line), |uri| {
                let lead = line.len() - line.trim_start().len();
                Cow::Owned(format!(
                    "{}{uri}{}",
                    &line[..lead],
                    &line[lead + trimmed.len()..]
                ))
            })
    }

    fn variable_context(&self) -> &str {
        self.serialized
            .get_or_init(|| hls::encode_variables(&self.variables))
    }

    fn bind_attributes<'line>(
        &self,
        policy: &FirstPartyPolicy,
        line: &'line str,
        start: usize,
        attributes: &str,
        context: &str,
    ) -> Cow<'line, str> {
        if !attributes.contains("URI=\"") {
            return Cow::Borrowed(line);
        }
        let mut rewritten = String::new();
        let mut copied = 0;
        for field in ATTRIBUTE.captures_iter(attributes) {
            let key = &field[1];
            if (key == "URI" || key.ends_with("-URI"))
                && let Some(original) = field.get(2)
                && let Some(uri) = self.resolve(policy, original.as_str(), context)
            {
                rewritten.push_str(&line[copied..start + original.start()]);
                rewritten.push_str(&uri);
                copied = start + original.end();
            }
        }
        if copied == 0 {
            return Cow::Borrowed(line);
        }
        rewritten.push_str(&line[copied..]);
        Cow::Owned(rewritten)
    }

    fn define(&mut self, attributes: &str) -> Option<String> {
        let mut name = None;
        let mut value = None;
        let mut import = None;
        let mut query = None;
        for attribute in ATTRIBUTE.captures_iter(attributes) {
            let Some(quoted) = attribute.get(2) else {
                continue;
            };
            match &attribute[1] {
                "NAME" => name = Some(quoted.as_str()),
                "VALUE" => value = Some(quoted.as_str()),
                "IMPORT" => import = Some(quoted.as_str()),
                "QUERYPARAM" => query = Some(quoted.as_str()),
                _ => {}
            }
        }
        let (name, value) = match (name, value, import, query) {
            (Some(name), Some(value), None, None) => (name, Cow::Borrowed(value)),
            (None, None, Some(name), None) => (
                name,
                Cow::Borrowed(self.binding.parent_variables.get(name)?.as_str()),
            ),
            (None, None, None, Some(name)) => (
                name,
                Cow::Owned(query_variable(self.binding.base.query()?, name)?),
            ),
            _ => return None,
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            || value.contains(['\r', '\n', '"'])
            || self.variables.contains_key(name)
        {
            return None;
        }
        let size = name.len() + value.len();
        if self.variable_bytes.saturating_add(size) > MAX_VARIABLE_BYTES {
            return None;
        }
        let replace_query = query.is_some()
            && !form_urlencoded::parse(self.binding.player_query.as_bytes())
                .find(|(key, _)| key == name)
                .is_some_and(|(_, visible)| visible == value);
        let definition =
            replace_query.then(|| format!("#EXT-X-DEFINE:NAME=\"{name}\",VALUE=\"{value}\""));
        self.variable_bytes += size;
        self.variables.insert(name.to_owned(), value.into_owned());
        self.serialized.take();
        definition
    }

    fn resolve(&self, policy: &FirstPartyPolicy, uri: &str, variables: &str) -> Option<String> {
        if uri.is_empty() {
            return None;
        }
        if uri.len() > MAX_EXPANDED_URI_BYTES {
            return None;
        }
        let normalized = super::html_decode(uri);
        let expanded = self.expand(&normalized)?;
        let destination = self.binding.base.join(&expanded).ok()?;
        if !matches!(destination.scheme(), "http" | "https")
            || !destination.username().is_empty()
            || destination.password().is_some()
        {
            return None;
        }
        if policy.is_playback_proxy(&destination) {
            return Some(hls::bound_path(self.binding.play, &destination, variables));
        }
        (Url::parse(&expanded).is_err()
            && destination.origin() == self.binding.base.origin()
            && destination
                .host_str()
                .is_some_and(|host| policy.is_first_party_host(host)))
        .then(|| destination.into())
    }

    fn expand<'uri>(&self, uri: &'uri str) -> Option<Cow<'uri, str>> {
        if !uri.contains("{$") {
            return Some(Cow::Borrowed(uri));
        }
        let mut references = VARIABLE.captures_iter(uri).peekable();
        if references.peek().is_none() {
            return Some(Cow::Borrowed(uri));
        }
        let mut expanded = String::new();
        let mut tail = 0;
        for reference in references {
            let matched = reference.get(0)?;
            let value = self.variables.get(&reference[1])?;
            let literal = &uri[tail..matched.start()];
            if expanded
                .len()
                .saturating_add(literal.len())
                .saturating_add(value.len())
                > MAX_EXPANDED_URI_BYTES
            {
                return None;
            }
            expanded.push_str(literal);
            expanded.push_str(value);
            tail = matched.end();
        }
        let remainder = &uri[tail..];
        if expanded.len().saturating_add(remainder.len()) > MAX_EXPANDED_URI_BYTES {
            return None;
        }
        expanded.push_str(remainder);
        Some(Cow::Owned(expanded))
    }
}

fn query_variable(query: &str, name: &str) -> Option<String> {
    query
        .split('&')
        .filter(|field| field.contains('='))
        .find_map(|field| {
            let raw = if field.contains('+') {
                Cow::Owned(field.replace('+', "%2B"))
            } else {
                Cow::Borrowed(field)
            };
            let (key, value) = form_urlencoded::parse(raw.as_bytes()).next()?;
            (key == name).then(|| value.into_owned())
        })
}
