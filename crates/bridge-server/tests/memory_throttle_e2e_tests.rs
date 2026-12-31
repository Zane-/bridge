//! End-to-end test verifying `AppState::with_memory_throttler` enforces host memory throttling
//! across the full `bridge-server` HTTP + bearer-auth + MCP stack.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bridge_core::{AgentRole, BridgeStore, CreateToken, MemoryThrottleConfig};
use bridge_mcp::{HostMemoryMetrics, MemoryPressureLevel, MemoryThrottler, NoopBridgeHooks};
use bridge_server::{AppState, AuthConfig, BridgeRuntimeStatus, build_router};
use bridge_store::SqliteStore;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const MIB: u64 = 1024 * 1024;
const TOTAL_64_GIB: u64 = 64 * 1024 * MIB;

#[tokio::test]
async fn server_mcp_enforces_memory_throttler_and_recovers() {
    let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory().unwrap());
    let issued = store
        .create_token(CreateToken {
            name: "e2e".to_string(),
            agent_id: "agent-a".to_string(),
            role: AgentRole::Agent,
            model: None,
        })
        .await
        .unwrap();

    let overloaded = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&overloaded);
    let throttler = Arc::new(MemoryThrottler::with_sampler(
        MemoryThrottleConfig {
            enabled: true,
            high_watermark_percent: 85,
            min_available_mib: 4096,
            respect_os_pressure: true,
            base_retry_after_secs: 5,
            max_retry_after_secs: 60,
            sample_cache_ms: 0,
        },
        move || {
            let avail_mib = if flag.load(Ordering::SeqCst) {
                2_048
            } else {
                32_768
            };
            let pressure = if flag.load(Ordering::SeqCst) {
                MemoryPressureLevel::Warn
            } else {
                MemoryPressureLevel::Normal
            };
            HostMemoryMetrics::from_bytes(TOTAL_64_GIB, avail_mib * MIB, pressure)
        },
    ));

    let state = AppState::new(
        store,
        Arc::new(NoopBridgeHooks),
        AuthConfig::fail_closed(),
        BridgeRuntimeStatus::default(),
        "http://127.0.0.1:0",
    )
    .with_memory_throttler(throttler);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, build_router(state)).await;
    });

    let client = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/mcp");

    let throttled_resp: Value = client
        .post(&mcp_url)
        .bearer_auth(&issued.plaintext)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "bridge_post",
                "arguments": { "project_slug": "default", "channel": "general", "body": "hello" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(throttled_resp["result"]["isError"], true);
    let body: Value = serde_json::from_str(
        throttled_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["code"], "throttled");
    assert_eq!(body["details"]["retryable"], true);
    assert_eq!(body["details"]["reason"], "memory_overloaded");

    // Once host memory recovers, the exact same tool call succeeds.
    overloaded.store(false, Ordering::SeqCst);
    let ok_resp: Value = client
        .post(&mcp_url)
        .bearer_auth(&issued.plaintext)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "bridge_post",
                "arguments": { "project_slug": "default", "channel": "general", "body": "hello after backoff" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok_resp["result"]["isError"], false);

    server.abort();
}
