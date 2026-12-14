use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vrcr_shared::log::Log;
use vrcr_shared::logutil::{self, UtcStamp};
use vrcr_shared::wire::{Player, ResolveRequest, ResolveResponse, action};

use crate::clock::Now;

pub const MAX_ENTRIES: usize = 500;
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub const FLUSH_DEBOUNCE: Duration = Duration::from_secs(5);
const EXPIRY_SAFETY_MARGIN: Duration = Duration::from_secs(30);
const DEFAULT_EXPIRY_TTL: Duration = Duration::from_secs(5 * 60);
const CACHE_VERSION: i32 = 2;

#[derive(Debug, Clone, PartialEq)]
pub struct CachedResolve {
    pub frame: Vec<u8>,
    pub action: String,
    pub reason: Option<String>,
    pub public_message: Option<String>,
    pub correlation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CacheCandidate {
    key: String,
    response_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheFile {
    #[serde(default = "one")]
    version: i32,
    #[serde(default, deserialize_with = "null_map")]
    entries: BTreeMap<String, Entry>,
}

fn one() -> i32 {
    1
}

fn null_map<'de, MapDeserializer: serde::Deserializer<'de>>(
    delta: MapDeserializer,
) -> Result<BTreeMap<String, Entry>, MapDeserializer::Error> {
    Ok(Option::deserialize(delta)?.unwrap_or_default())
}

impl Default for CacheFile {
    fn default() -> Self {
        CacheFile {
            version: CACHE_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Entry {
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    node: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    player: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format_arg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response: Option<ResolveResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    correlation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fetched_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<String>,
}

#[derive(Default, Serialize)]
pub struct Key<'request> {
    pub node: &'request str,
    pub url: &'request str,
    pub player: Option<&'request str>,
    pub format_arg: Option<&'request str>,
    pub max_height: Option<i32>,
    pub selection: Selection<'request>,
}

#[derive(Default, Serialize)]
pub struct Selection<'request> {
    accept_protocols: Option<Vec<&'request str>>,
    accept_codecs: Option<Vec<&'request str>>,
    max_audio_channels: Option<i32>,
    prefer_highest: bool,
    audio_lang: Option<&'request str>,
    protocol_version: Option<i32>,
}

impl<'request> Key<'request> {
    pub(crate) fn for_request(node: &'request str, request: &'request ResolveRequest) -> Self {
        Self {
            node,
            url: &request.url,
            player: request.player.map(Player::as_str),
            format_arg: request.vrchat_format_arg.as_deref(),
            max_height: request.max_height,
            selection: Selection {
                accept_protocols: sorted(request.accept_protocols.as_deref()),
                accept_codecs: sorted(request.accept_codecs.as_deref()),
                max_audio_channels: request.max_audio_channels,
                prefer_highest: request.prefer_highest == Some(true),
                audio_lang: request
                    .extra
                    .get("audio_lang")
                    .and_then(serde_json::Value::as_str),
                protocol_version: request.protocol_version.filter(|version| *version > 1),
            },
        }
    }

    pub fn hash(&self) -> String {
        struct HashWriter(Sha256);

        impl std::io::Write for HashWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.update(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut writer = HashWriter(Sha256::new());
        serde_json::to_writer(&mut writer, self)
            .expect("resolve cache keys contain serializable fields");
        let digest = writer.0.finalize();
        hex::encode(&digest[..16])
    }

    fn usable(&self) -> bool {
        !self.node.is_empty() && !self.url.is_empty()
    }
}

fn sorted(values: Option<&[String]>) -> Option<Vec<&str>> {
    let mut values: Vec<_> = values?.iter().map(String::as_str).collect();
    values.sort_unstable();
    Some(values)
}

struct Inner {
    file: CacheFile,
    loaded: bool,
    dirty: bool,
    due: Option<Instant>,
    flusher: bool,
}

struct Shared {
    path: PathBuf,
    now: Now,
    debounce: Duration,
    log: Log,
    inner: Mutex<Inner>,
    wake: Condvar,
}

pub struct ResolveCache {
    shared: Arc<Shared>,
}

impl ResolveCache {
    pub fn new(path: PathBuf, now: Now, log: Log) -> ResolveCache {
        ResolveCache::with_debounce(path, now, log, FLUSH_DEBOUNCE)
    }

    pub fn with_debounce(path: PathBuf, now: Now, log: Log, debounce: Duration) -> ResolveCache {
        ResolveCache {
            shared: Arc::new(Shared {
                path,
                now,
                debounce,
                log,
                inner: Mutex::new(Inner {
                    file: CacheFile::default(),
                    loaded: false,
                    dirty: false,
                    due: None,
                    flusher: false,
                }),
                wake: Condvar::new(),
            }),
        }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.shared.path
    }

    pub fn lookup(&self, key: &Key<'_>, request_id: &str) -> Option<CachedResolve> {
        self.lookup_attributed(key, request_id).map(|(hit, _)| hit)
    }

    pub(crate) fn lookup_attributed(
        &self,
        key: &Key<'_>,
        request_id: &str,
    ) -> Option<(CachedResolve, CacheCandidate)> {
        if !key.usable() {
            return None;
        }
        let hash = key.hash();
        let now = (self.shared.now)();
        let mut guard = self.shared.loaded();
        let entry = guard.file.entries.get(&hash)?;
        if !is_live(entry.expires_at.as_deref(), now) {
            guard.file.entries.remove(&hash);
            guard.dirty = true;
            self.schedule(&mut guard);
            return None;
        }
        let mut copy = entry.response.clone()?;
        let correlation_id = entry.correlation_id.clone();
        let candidate = CacheCandidate {
            key: hash,
            response_id: copy.id.clone(),
        };
        drop(guard);
        copy.id = request_id.to_owned();
        let public_message = copy.public_message.take();
        let frame = serde_json::to_vec(&copy).ok()?;
        let action = if copy.action.is_empty() {
            action::RESOLVED.to_owned()
        } else {
            copy.action
        };
        Some((
            CachedResolve {
                frame,
                action,
                reason: copy.reason,
                public_message,
                correlation_id,
            },
            candidate,
        ))
    }

    pub fn store(&self, key: &Key<'_>, response: &ResolveResponse) -> Option<String> {
        self.store_attributed(key, response, None)
            .map(|(expires, _)| expires)
    }

    pub(crate) fn store_attributed(
        &self,
        key: &Key<'_>,
        response: &ResolveResponse,
        correlation_id: Option<&str>,
    ) -> Option<(String, CacheCandidate)> {
        if response.action != action::RESOLVED || !key.usable() {
            return None;
        }
        let now = (self.shared.now)();
        let expires_at = match response.expires_at.as_deref() {
            Some(text) if !text.is_empty() => text.to_owned(),
            _ => logutil::iso8601_utc(now + DEFAULT_EXPIRY_TTL),
        };
        let hash = key.hash();
        if !is_live(Some(&expires_at), now) {
            let mut guard = self.shared.loaded();
            if guard.file.entries.remove(&hash).is_some() {
                guard.dirty = true;
                self.schedule(&mut guard);
            }
            drop(guard);
            return None;
        }
        let mut stored = response.clone();
        stored.expires_at = Some(expires_at.clone());
        let entry = Entry {
            key: Some(hash.clone()),
            node: Some(key.node.to_owned()),
            url: Some(key.url.to_owned()),
            player: key.player.map(str::to_owned),
            format_arg: key.format_arg.map(str::to_owned),
            response: Some(stored),
            correlation_id: correlation_id.map(str::to_owned),
            fetched_at: Some(logutil::iso8601_utc(now)),
            expires_at: Some(expires_at.clone()),
        };
        let mut guard = self.shared.loaded();
        guard.file.entries.insert(hash.clone(), entry);
        evict_past_cap(&mut guard.file.entries);
        guard.dirty = true;
        self.schedule(&mut guard);
        drop(guard);
        Some((
            expires_at,
            CacheCandidate {
                key: hash,
                response_id: response.id.clone(),
            },
        ))
    }

    pub(crate) fn evict_candidate(&self, candidate: &CacheCandidate, resolved: &str) -> usize {
        self.evict_matching(|key, entry| {
            key == &candidate.key
                && entry.response.as_ref().is_some_and(|response| {
                    response.id == candidate.response_id
                        && response.url.as_deref() == Some(resolved)
                })
        })
    }

    pub fn evict_by_url(&self, url: &str) -> usize {
        if url.is_empty() {
            return 0;
        }
        let wanted = vrcr_shared::source_url::normalize(url);
        let matches = |candidate: Option<&str>| {
            candidate.is_some_and(|text| {
                text == url || vrcr_shared::source_url::normalize(text) == wanted
            })
        };
        self.evict_matching(|_, entry| {
            matches(entry.url.as_deref())
                || matches(
                    entry
                        .response
                        .as_ref()
                        .and_then(|response| response.url.as_deref()),
                )
        })
    }

    pub(crate) fn evict_rejected(
        &self,
        source: &str,
        resolved: &str,
        correlation_id: Option<&str>,
    ) -> usize {
        self.evict_matching(|_, entry| {
            entry.url.as_deref() == Some(source)
                && entry
                    .response
                    .as_ref()
                    .and_then(|response| response.url.as_deref())
                    == Some(resolved)
                && correlation_id.is_none_or(|id| {
                    entry
                        .correlation_id
                        .as_deref()
                        .is_none_or(|stored| stored == id)
                })
        })
    }

    fn evict_matching(&self, matches: impl Fn(&String, &Entry) -> bool) -> usize {
        let mut guard = self.shared.loaded();
        let before = guard.file.entries.len();
        guard.file.entries.retain(|key, entry| !matches(key, entry));
        let removed = before - guard.file.entries.len();
        if removed > 0 {
            guard.dirty = true;
            self.schedule(&mut guard);
        }
        drop(guard);
        removed
    }

    pub fn source_url_for_resolved(&self, resolved_url: &str) -> Option<String> {
        if resolved_url.is_empty() {
            return None;
        }
        let guard = self.shared.loaded();
        guard
            .file
            .entries
            .values()
            .find(|entry| {
                entry
                    .response
                    .as_ref()
                    .and_then(|resolve_response| resolve_response.url.as_deref())
                    == Some(resolved_url)
            })
            .and_then(|entry| entry.url.clone())
            .filter(|url| !url.is_empty())
    }

    pub fn count(&self) -> usize {
        self.shared.loaded().file.entries.len()
    }

    pub fn flush_now(&self) {
        self.shared.flush_now();
    }

    fn schedule(&self, guard: &mut MutexGuard<'_, Inner>) {
        guard.due = Some(Instant::now() + self.shared.debounce);
        if guard.flusher {
            self.shared.wake.notify_all();
            return;
        }
        let shared = std::sync::Arc::clone(&self.shared);
        guard.flusher = std::thread::Builder::new()
            .name("resolve-cache-flush".to_owned())
            .spawn(move || shared.flush_loop())
            .is_ok();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn loaded(&self) -> MutexGuard<'_, Inner> {
        let mut guard = self.lock();
        if !guard.loaded {
            let mut file = self.load_file().unwrap_or_default();
            let now = (self.now)();
            let before = file.entries.len();
            file.entries
                .retain(|_, entry| is_live(entry.expires_at.as_deref(), now));
            guard.dirty |= file.entries.len() != before;
            guard.file = file;
            guard.loaded = true;
        }
        guard
    }

    fn flush_loop(&self) {
        let mut guard = self.lock();
        loop {
            match guard.due {
                None => {
                    guard.flusher = false;
                    return;
                }
                Some(due) => {
                    let now = Instant::now();
                    if now < due {
                        guard = self
                            .wake
                            .wait_timeout(guard, due - now)
                            .map(|(guard, _)| guard)
                            .unwrap_or_else(|poisoned| poisoned.into_inner().0);
                        continue;
                    }
                    guard.due = None;
                    drop(guard);
                    self.flush_now();
                    guard = self.lock();
                }
            }
        }
    }

    fn flush_now(&self) {
        let snapshot = {
            let mut guard = self.lock();
            if !guard.dirty {
                return;
            }
            guard.dirty = false;
            guard.file.clone()
        };
        self.save_file(&snapshot);
    }

    fn load_file(&self) -> Option<CacheFile> {
        let meta = fs::metadata(&self.path).ok()?;
        if meta.len() > MAX_FILE_BYTES {
            self.log.line(&format!(
                "[resolve-cache] oversized cache file at {} ({} bytes; cap {MAX_FILE_BYTES}) -- renaming aside, treating as cache miss",
                self.path.display(),
                meta.len()
            ));
            let utc_stamp = UtcStamp::at((self.now)());
            let mut aside = self.path.as_os_str().to_owned();
            aside.push(format!(
                ".oversized-{:04}{:02}{:02}{:02}{:02}{:02}",
                utc_stamp.year,
                utc_stamp.month,
                utc_stamp.day,
                utc_stamp.hour,
                utc_stamp.minute,
                utc_stamp.second
            ));
            let _ = fs::rename(&self.path, PathBuf::from(aside));
            return None;
        }
        let bytes = fs::read(&self.path).ok()?;
        serde_json::from_slice::<Option<CacheFile>>(&bytes)
            .ok()
            .flatten()
            .filter(|file| file.version == CACHE_VERSION)
    }

    fn save_file(&self, file: &CacheFile) {
        let mut temporary_directory = self.path.as_os_str().to_owned();
        temporary_directory.push(".new");
        let temporary_directory = PathBuf::from(temporary_directory);
        let result = (|| -> std::io::Result<()> {
            if let Some(dir) = self
                .path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
            {
                fs::create_dir_all(dir)?;
            }
            fs::write(
                &temporary_directory,
                serde_json::to_vec(file).map_err(std::io::Error::other)?,
            )?;
            fs::rename(&temporary_directory, &self.path)
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&temporary_directory);
            self.log
                .line(&format!("[resolve-cache] flush failed: {:?}", error.kind()));
        }
    }
}

fn is_live(expires_at: Option<&str>, now: SystemTime) -> bool {
    expires_at
        .and_then(logutil::parse_iso8601_utc)
        .is_some_and(|time| time > now + EXPIRY_SAFETY_MARGIN)
}

fn evict_past_cap(entries: &mut BTreeMap<String, Entry>) {
    if entries.len() <= MAX_ENTRIES {
        return;
    }
    let mut by_age: Vec<(String, String)> = entries
        .iter()
        .map(|(key, entry)| (entry.fetched_at.clone().unwrap_or_default(), key.clone()))
        .collect();
    by_age.sort();
    let excess = entries.len() - MAX_ENTRIES;
    for (_, key) in by_age.into_iter().take(excess) {
        entries.remove(&key);
    }
}
