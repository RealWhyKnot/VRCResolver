use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use vrcr_shared::native_fallback::MAX_ENTRIES;

use super::*;

fn native_hosts(harness: &Harness) -> Vec<String> {
    harness
        .client
        .native_fallback()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entries()
        .to_vec()
}

fn blocks(harness: &Harness, url: &str) -> bool {
    harness
        .client
        .native_fallback()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .matches_url(url)
}

#[tokio::test]
async fn full_welcome_sets_the_native_fallback_hosts() {
    let harness = Harness::v3(false);

    harness.json(r#"{"action":"welcome","protocol_version":3,"node":"node1","features":["welcome_native_fallback"],"welcome_hash":"h1","node_region":"eu","native_fallback_hosts":["*.native.example.test","ksync.arcanescripts.com"]}"#)
        .await;

    assert_eq!(
        native_hosts(&harness),
        ["*.native.example.test", "ksync.arcanescripts.com"].map(str::to_owned)
    );
    assert!(blocks(&harness, "https://ksync.arcanescripts.com/watch/1"));
    assert!(blocks(&harness, "https://cdn.native.example.test/a.mp4"));
    assert!(!blocks(
        &harness,
        "https://evilksync.arcanescripts.com/watch/1"
    ));
    let entry = harness
        .client
        .inner
        .welcome_cache
        .get(PROXY_HOST)
        .unwrap_or_else(|| panic!("not cached"));
    assert_eq!(
        entry.native_fallback_hosts,
        Some(
            ["*.native.example.test", "ksync.arcanescripts.com"]
                .map(str::to_owned)
                .to_vec()
        )
    );
}

#[tokio::test]
async fn full_welcome_without_native_fallback_hosts_clears_the_list() {
    let harness = Harness::v3(false);
    harness.json(r#"{"action":"welcome","protocol_version":3,"node":"node1","features":[],"welcome_hash":"h1","native_fallback_hosts":["ksync.arcanescripts.com"]}"#)
        .await;
    assert!(blocks(&harness, "https://ksync.arcanescripts.com/"));

    harness.json(r#"{"action":"welcome","protocol_version":3,"node":"node1","features":[],"welcome_hash":"h2","node_region":"eu"}"#)
        .await;

    assert_eq!(native_hosts(&harness), Vec::<String>::new());
    assert!(!blocks(&harness, "https://ksync.arcanescripts.com/"));
}

#[tokio::test]
async fn legacy_welcome_clears_the_native_fallback_hosts() {
    let harness = Harness::new();
    harness.json(r#"{"action":"welcome","protocol_version":3,"node":"node1","features":[],"native_fallback_hosts":["ksync.arcanescripts.com"]}"#)
        .await;
    assert!(blocks(&harness, "https://ksync.arcanescripts.com/"));

    harness
        .json(r#"{"action":"welcome","protocol_version":1,"node":"fake"}"#)
        .await;

    assert!(!blocks(&harness, "https://ksync.arcanescripts.com/"));
}

#[tokio::test]
async fn cached_welcome_restores_the_native_fallback_hosts() {
    let harness = Harness::v3(true);
    assert!(!blocks(&harness, "https://ksync.arcanescripts.com/"));

    harness.json(r#"{"action":"welcome_cached","protocol_version":3,"node":"node1","negotiated_format":"msgpack","node_region":"eu"}"#)
        .await;

    assert_eq!(
        native_hosts(&harness),
        vec!["ksync.arcanescripts.com".to_owned()]
    );
    assert!(blocks(&harness, "https://ksync.arcanescripts.com/"));
}

#[tokio::test]
async fn cached_welcome_keeps_the_list_from_the_last_full_welcome() {
    let harness = Harness::v3(false);
    harness.json(r#"{"action":"welcome","protocol_version":3,"node":"node1","features":[],"welcome_hash":"h1","native_fallback_hosts":["*.native.example.test"]}"#)
        .await;

    harness
        .json(r#"{"action":"welcome_cached","protocol_version":3,"node":"node1"}"#)
        .await;

    assert_eq!(
        native_hosts(&harness),
        vec!["*.native.example.test".to_owned()]
    );
}

#[tokio::test]
async fn unparseable_welcome_clears_the_native_fallback_hosts() {
    let harness = Harness::v3(false);
    harness.json(r#"{"action":"welcome","protocol_version":3,"node":"node1","features":[],"native_fallback_hosts":["ksync.arcanescripts.com"]}"#)
        .await;
    assert!(blocks(&harness, "https://ksync.arcanescripts.com/"));

    harness
        .json(r#"{"action":"welcome","protocol_version":"three"}"#)
        .await;

    assert!(!blocks(&harness, "https://ksync.arcanescripts.com/"));
}

#[tokio::test]
async fn oversized_wire_list_is_capped() {
    let harness = Harness::v3(false);
    let hosts: Vec<String> = (0..=MAX_ENTRIES)
        .map(|index| format!("h{index:04}.test"))
        .collect();
    let frame = serde_json::json!({
        "action": action::WELCOME, "protocol_version": 3, "node": "node1",
        "features": [], "welcome_hash": "big", "native_fallback_hosts": hosts,
    });

    harness.json(&frame.to_string()).await;

    assert_eq!(native_hosts(&harness).len(), MAX_ENTRIES);
    assert!(!blocks(
        &harness,
        &format!("https://{}/", hosts[MAX_ENTRIES])
    ));
}

#[derive(Default)]
struct CountingMesh(AtomicUsize);

impl Mesh for CountingMesh {
    fn current_node_host(&self) -> String {
        PROXY_HOST.to_owned()
    }
    fn is_connected(&self) -> bool {
        true
    }
    async fn resolve(&self, request: &ResolveRequest, _: Instant) -> Result<MeshResult, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let response = ResolveResponse {
            action: action::RESOLVED.to_owned(),
            id: request.id.clone(),
            url: Some("https://cdn.example.org/v.m3u8".to_owned()),
            ..ResolveResponse::default()
        };
        Ok(MeshResult {
            frame: serde_json::to_vec(&response)
                .map_err(|error| format!("encoding the resolved frame failed: {error}"))?,
            action: action::RESOLVED.to_owned(),
            reason: None,
            retry_after_ms: None,
        })
    }
    fn send_playback_feedback(&self, _: crate::ipc::Feedback) {}
}

async fn ask_ipc(ipc: &crate::ipc::Ipc<CountingMesh>, id: &str) -> Value {
    let (mut client, mut server) = tokio::io::duplex(65536);
    let line = format!(
        "{{\"action\":\"resolve\",\"id\":\"{id}\",\"url\":\"https://ksync.arcanescripts.com/watch/7\",\"player\":\"avpro\"}}\n"
    );
    client
        .write_all(line.as_bytes())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    ipc.handle(&mut server).await;
    drop(server);
    let mut output = String::new();
    client
        .read_to_string(&mut output)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    serde_json::from_str(output.trim()).unwrap_or_else(|error| panic!("{error}: {output}"))
}

#[tokio::test]
async fn welcome_list_reaches_the_ipc_fast_path_and_a_later_welcome_lifts_it() {
    let harness = Harness::v3(false);
    let mesh = Arc::new(CountingMesh::default());
    let ipc = crate::ipc::Ipc::builder(
        Arc::clone(&mesh),
        harness.client.inner.console.clone(),
        Log::disabled(),
    )
    .native_fallback(harness.client.native_fallback())
    .build();

    harness.json(r#"{"action":"welcome","protocol_version":3,"node":"node1","features":["welcome_native_fallback"],"welcome_hash":"h1","native_fallback_hosts":["ksync.arcanescripts.com"]}"#)
        .await;
    let skipped = ask_ipc(&ipc, "f1").await;

    assert_eq!(skipped["action"], action::FALLBACK_NATIVE);
    assert_eq!(skipped["reason"], fallback::NATIVE_FALLBACK_HOST);
    assert_eq!(mesh.0.load(Ordering::SeqCst), 0);

    harness.json(r#"{"action":"welcome","protocol_version":3,"node":"node1","features":[],"welcome_hash":"h2"}"#)
        .await;
    let resolved = ask_ipc(&ipc, "f2").await;

    assert_eq!(resolved["action"], action::RESOLVED);
    assert_eq!(mesh.0.load(Ordering::SeqCst), 1);
}
