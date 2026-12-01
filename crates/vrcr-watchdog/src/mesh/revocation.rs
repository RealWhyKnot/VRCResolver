use std::sync::Arc;

use vrcr_shared::console::{Component, Console};
use vrcr_shared::logutil::{bare_host, sanitize_for_console};

use super::client::Revocation;
use crate::emitted::EmittedUrls;
use crate::og_hint::{self, OgFallbackHint};
use crate::resolve_cache::ResolveCache;

pub fn handler(
    cache: Arc<ResolveCache>,
    hint: Arc<OgFallbackHint>,
    emitted: Arc<EmittedUrls>,
    console: Console,
) -> impl Fn(&Revocation) + Send + Sync + 'static {
    move |revocation| {
        let Some(origin) = emitted.origin_for_revocation(
            &revocation.request_id,
            revocation.correlation_id.as_deref(),
            revocation.url.as_deref(),
        ) else {
            return;
        };
        let reason = sanitize_for_console(revocation.reason.as_deref().unwrap_or("?"), 32);
        let host = bare_host(&origin.source_url);
        let emitted_at = emitted.emitted_at(&revocation.request_id).or_else(|| {
            revocation
                .correlation_id
                .as_deref()
                .and_then(|correlation_id| emitted.emitted_at(correlation_id))
        });
        if emitted_at.is_some_and(|at| hint.played_since(&origin.source_url, at)) {
            console.log_write(
                Component::Mesh,
                &format!(
                    "server withdrew a resolved link host={host} reason={reason} og_hint=off played_since=true"
                ),
            );
            return;
        }
        let (evicted, lease) = og_hint::arm(Some(&cache), Some(&hint), &origin.source_url);
        console.log_write(
            Component::Mesh,
            &format!(
                "server withdrew a resolved link host={host} reason={reason} evicted={evicted} og_hint={}",
                og_hint::lease_label(lease)
            ),
        );
    }
}
