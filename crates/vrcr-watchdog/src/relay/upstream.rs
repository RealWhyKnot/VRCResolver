use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{Stream, StreamExt, TryStreamExt};
use http::{HeaderMap, Method, StatusCode};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect;
use url::{Host, Url};
use vrcr_shared::url_guard;

pub const MAX_REDIRECTS: usize = 5;
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub const TCP_KEEPALIVE: Duration = Duration::from_secs(30);

pub type BodyStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;
pub type Sending<'a> =
    Pin<Box<dyn Future<Output = Result<UpstreamResponse, UpstreamError>> + Send + 'a>>;

#[derive(Clone)]
pub struct UpstreamRequest {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
}

pub struct UpstreamResponse {
    pub direct: bool,
    pub final_url: Option<Url>,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: BodyStream,
}

impl UpstreamResponse {
    pub fn cf_ray(&self) -> Option<String> {
        cf_ray(&self.headers)
    }
}

pub fn cf_ray(headers: &HeaderMap) -> Option<String> {
    let value = headers.get("cf-ray")?.to_str().ok()?.trim();
    (!value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    .then(|| value.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamError {
    pub kind: &'static str,
    pub message: String,
}

impl UpstreamError {
    pub fn new(kind: &'static str, message: impl Into<String>) -> UpstreamError {
        UpstreamError {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.kind, self.message)
    }
}

pub trait Upstream: Send + Sync {
    fn send(&self, request: UpstreamRequest) -> Sending<'_>;
}

pub fn blocked_message(addr: std::net::IpAddr) -> String {
    format!("Refused connection to a blocked internal address ({addr}).")
}

pub fn blocked_literal(url: &Url) -> Option<std::net::IpAddr> {
    let ip = match url.host()? {
        Host::Ipv4(v4) => std::net::IpAddr::V4(v4),
        Host::Ipv6(v6) => std::net::IpAddr::V6(v6),
        Host::Domain(_) => return None,
    };
    url_guard::is_blocked(ip).then_some(ip)
}

pub struct ReqwestUpstream {
    client: reqwest::Client,
}

impl ReqwestUpstream {
    pub fn new(tls: rustls::ClientConfig) -> Result<ReqwestUpstream, String> {
        ReqwestUpstream::build(tls, &[])
    }

    pub fn with_overrides(
        tls: rustls::ClientConfig,
        overrides: &[(&str, SocketAddr)],
    ) -> Result<ReqwestUpstream, String> {
        ReqwestUpstream::build(tls, overrides)
    }

    fn build(
        tls: rustls::ClientConfig,
        overrides: &[(&str, SocketAddr)],
    ) -> Result<ReqwestUpstream, String> {
        let mut builder = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .dns_resolver(GuardedResolver)
            .redirect(redirect::Policy::none())
            .referer(false)
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .tcp_keepalive(Some(TCP_KEEPALIVE))
            .tcp_nodelay(true);
        for (host, addr) in overrides {
            builder = builder.resolve(host, *addr);
        }
        let client = builder
            .build()
            .map_err(|error| format!("configure upstream HTTP client: {error}"))?;
        Ok(ReqwestUpstream { client })
    }
}

impl Upstream for ReqwestUpstream {
    fn send(&self, request: UpstreamRequest) -> Sending<'_> {
        Box::pin(async move {
            let mut url = request.url;
            let mut headers = request.headers;
            let mut redirected = false;
            let mut count = 0;
            let response = loop {
                if let Some(ip) = blocked_literal(&url) {
                    return Err(UpstreamError::new("blocked_address", blocked_message(ip)));
                }
                let response = self
                    .client
                    .request(request.method.clone(), url.clone())
                    .headers(headers.clone())
                    .send()
                    .await
                    .map_err(describe)?;
                if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308)
                    && let Some(location) = response
                        .headers()
                        .get(http::header::LOCATION)
                        .and_then(|header| header.to_str().ok())
                    && let Ok(next) = url.join(location)
                {
                    count += 1;
                    if count > MAX_REDIRECTS {
                        return Err(UpstreamError::new("redirect_limit", "too many redirects"));
                    }
                    if url.origin() != next.origin() {
                        super::headers::retain_playback_headers(&mut headers);
                    }
                    url = next;
                    redirected = true;
                    continue;
                }
                break response;
            };
            let status = response.status();
            let headers = response.headers().clone();
            let body: BodyStream = Box::pin(response.bytes_stream().map_err(io::Error::other));
            Ok(UpstreamResponse {
                direct: !redirected,
                final_url: Some(url),
                status,
                headers,
                body,
            })
        })
    }
}

fn describe(error: reqwest::Error) -> UpstreamError {
    let error = error.without_url();
    let mut message = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    let kind = if message.contains("blocked internal address") {
        "blocked_address"
    } else if error.is_timeout() {
        "timeout"
    } else if error.is_redirect() {
        "redirect_error"
    } else if error.is_connect() {
        "connect_error"
    } else {
        "request_error"
    };
    UpstreamError::new(kind, message)
}

struct GuardedResolver;

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if let Some(bad) = addrs
                .iter()
                .find(|socket_addr| url_guard::is_blocked(socket_addr.ip()))
            {
                let err =
                    io::Error::new(io::ErrorKind::PermissionDenied, blocked_message(bad.ip()));
                return Err(Box::<dyn std::error::Error + Send + Sync>::from(err));
            }
            let addrs: Addrs = Box::new(addrs.into_iter());
            Ok(addrs)
        })
    }
}

pub fn empty_body() -> BodyStream {
    Box::pin(futures_util::stream::empty())
}

pub fn body_from_chunks(chunks: Vec<Bytes>) -> BodyStream {
    Box::pin(futures_util::stream::iter(chunks.into_iter().map(Ok)))
}

pub fn shared(upstream: impl Upstream + 'static) -> Arc<dyn Upstream> {
    Arc::new(upstream)
}

pub async fn collect(mut body: BodyStream) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    while let Some(chunk) = body.next().await {
        output.extend_from_slice(&chunk?);
    }
    Ok(output)
}
