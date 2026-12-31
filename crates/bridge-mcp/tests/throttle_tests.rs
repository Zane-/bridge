//! Integration tests for MCP host memory-pressure throttling, exempt tools, recovery,
//! `SERVER_INSTRUCTIONS` backoff directives, and stdio pass-through.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bridge_core::{AgentRole, MemoryThrottleConfig};
use bridge_mcp::{
    HostMemoryMetrics, McpCaller, McpState, MemoryPressureLevel, MemoryThrottler,
    parse_macos_sysctl_memory, parse_macos_vm_stat, parse_proc_meminfo, run_stdio_bridge_with_io,
};
use serde_json::{Value, json};
use tokio::io::BufReader;

use common::{MockStore, RecordingHooks, call_tool, spawn_mcp_server};

const MIB: u64 = 1024 * 1024;
const TOTAL_64_GIB: u64 = 64 * 1024 * MIB;

fn make_metrics(available_mib: u64, pressure: MemoryPressureLevel) -> Option<HostMemoryMetrics> {
    HostMemoryMetrics::from_bytes(TOTAL_64_GIB, available_mib * MIB, pressure)
}

#[tokio::test]
async fn mcp_throttles_when_overloaded_allows_exempt_and_recovers() {
    let store = Arc::new(MockStore::new());
    let hooks = Arc::new(RecordingHooks::default());
    let overloaded = Arc::new(AtomicBool::new(true));
    let overloaded_flag = Arc::clone(&overloaded);

    let throttler = Arc::new(MemoryThrottler::with_sampler(
        MemoryThrottleConfig {
            enabled: true,
            high_watermark_percent: 88,
            min_available_mib: 4096,
            respect_os_pressure: true,
            base_retry_after_secs: 5,
            max_retry_after_secs: 60,
            sample_cache_ms: 0,
        },
        move || {
            if overloaded_flag.load(Ordering::SeqCst) {
                // 92% used (5120 MiB available of 64 GiB) + warn pressure
                make_metrics(5_120, MemoryPressureLevel::Warn)
            } else {
                // 40% used (38912 MiB available of 64 GiB) + normal pressure
                make_metrics(38_912, MemoryPressureLevel::Normal)
            }
        },
    ));

    let state = Arc::new(McpState::with_hooks(store, hooks).with_throttler(throttler));
    let caller = McpCaller::new("agent-a", AgentRole::Agent);
    let (addr, handle) = spawn_mcp_server(state, Some(caller)).await.unwrap();
    let base_url = format!("http://{addr}");
    let client = reqwest::Client::new();

    // Protocol lifecycle (initialize) stays open under overload and carries backoff directives.
    let init_resp: Value = client
        .post(format!("{base_url}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let instructions = init_resp["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("throttled"));
    assert!(instructions.contains("exponential backoff"));
    assert!(instructions.contains("retry_after_secs"));

    // Standard mutating/read tool calls are rejected with structured retryable throttled JSON.
    let (is_err, payload) = call_tool(
        &client,
        &base_url,
        "bridge_post",
        json!({ "project_slug": "demo", "channel": "general", "body": "hello" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(payload["code"], "throttled");
    assert_eq!(payload["details"]["retryable"], true);
    assert_eq!(payload["details"]["reason"], "memory_overloaded");
    assert_eq!(payload["details"]["backoff_strategy"], "exponential");
    assert_eq!(payload["details"]["tool"], "bridge_post");
    assert_eq!(payload["details"]["retry_after_secs"], 5);
    assert_eq!(payload["details"]["retry_after_ms"], 5_000);
    assert_eq!(payload["details"]["memory_used_percent"], 92);
    assert_eq!(payload["details"]["pressure_level"], "warn");

    // Heavy tools receive a larger backoff hint (2x base = 10s).
    let (heavy_err, heavy_payload) = call_tool(
        &client,
        &base_url,
        "bridge_github_sync",
        json!({ "project": "demo" }),
    )
    .await
    .unwrap();
    assert!(heavy_err);
    assert_eq!(heavy_payload["code"], "throttled");
    assert_eq!(heavy_payload["details"]["retry_after_secs"], 10);

    // Exempt cleanup & observability tools remain available under overload.
    let (who_err, _) = call_tool(&client, &base_url, "bridge_who", json!({}))
        .await
        .unwrap();
    assert!(!who_err, "bridge_who must stay exempt from throttling");

    let (ack_err, ack_payload) = call_tool(&client, &base_url, "bridge_ack", json!({ "seq": 1 }))
        .await
        .unwrap();
    assert!(
        !ack_err || ack_payload["code"] != "throttled",
        "bridge_ack must stay exempt from throttling: {ack_payload}"
    );

    // Flip host memory back to healthy -> calls immediately succeed.
    overloaded.store(false, Ordering::SeqCst);
    let (post_err, post_payload) = call_tool(
        &client,
        &base_url,
        "bridge_post",
        json!({ "project_slug": "demo", "channel": "general", "body": "recovered" }),
    )
    .await
    .unwrap();
    assert!(!post_err, "expected success after recovery: {post_payload}");
    assert_eq!(post_payload["body"], "recovered");

    handle.abort();
}

#[tokio::test]
async fn mcp_throttles_on_min_available_floor_and_critical_pressure_while_preserving_rbac() {
    let store = Arc::new(MockStore::new());
    let throttler = Arc::new(MemoryThrottler::with_sampler(
        MemoryThrottleConfig {
            enabled: true,
            high_watermark_percent: 98, // high %, so only floor / OS pressure triggers
            min_available_mib: 4096,
            respect_os_pressure: true,
            base_retry_after_secs: 5,
            max_retry_after_secs: 60,
            sample_cache_ms: 0,
        },
        // 3072 MiB available (< 4096 MiB floor) + critical OS pressure
        || make_metrics(3_072, MemoryPressureLevel::Critical),
    ));

    let state = Arc::new(McpState::new(store).with_throttler(throttler));
    let caller = McpCaller::new("reader-a", AgentRole::ReadOnly);
    let (addr, handle) = spawn_mcp_server(state, Some(caller)).await.unwrap();
    let base_url = format!("http://{addr}");
    let client = reqwest::Client::new();

    // ReadOnly caller invoking a mutating tool still gets `forbidden` (never throttled).
    let (forb_err, forb_payload) = call_tool(
        &client,
        &base_url,
        "bridge_post",
        json!({ "channel": "general", "body": "nope" }),
    )
    .await
    .unwrap();
    assert!(forb_err);
    assert_eq!(forb_payload["code"], "forbidden");

    // Permitted read tool is throttled with Critical escalation (2x base = 10s).
    let (read_err, read_payload) = call_tool(
        &client,
        &base_url,
        "bridge_read",
        json!({ "channel": "general" }),
    )
    .await
    .unwrap();
    assert!(read_err);
    assert_eq!(read_payload["code"], "throttled");
    assert_eq!(read_payload["details"]["retry_after_secs"], 10);
    assert_eq!(read_payload["details"]["pressure_level"], "critical");
    assert_eq!(read_payload["details"]["memory_available_mib"], 3_072);

    // Unknown tool still returns JSON-RPC invalid params error instead of throttled.
    let unknown_resp: Value = client
        .post(format!("{base_url}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": { "name": "bridge_does_not_exist", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unknown_resp["error"]["code"], -32602);

    handle.abort();
}

#[tokio::test]
async fn stdio_bridge_passes_throttled_tool_result_through_cleanly() {
    let store = Arc::new(MockStore::new());
    let throttler = Arc::new(MemoryThrottler::with_sampler(
        MemoryThrottleConfig {
            enabled: true,
            high_watermark_percent: 85,
            min_available_mib: 0,
            respect_os_pressure: false,
            base_retry_after_secs: 5,
            max_retry_after_secs: 60,
            sample_cache_ms: 0,
        },
        || make_metrics(6_144, MemoryPressureLevel::Normal), // ~90% used
    ));

    let state = Arc::new(McpState::new(store).with_throttler(throttler));
    let (addr, handle) = spawn_mcp_server(state, None).await.unwrap();
    let hub_url = format!("http://{addr}");

    let input = format!(
        "{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "bridge_post",
                "arguments": { "channel": "general", "body": "ping" }
            }
        })
    );
    let reader = BufReader::new(input.as_bytes());
    let mut output = Vec::new();
    run_stdio_bridge_with_io(hub_url, None, reader, &mut output)
        .await
        .unwrap();

    let out_str = String::from_utf8(output).unwrap();
    let resp: Value = serde_json::from_str(out_str.trim()).unwrap();
    assert_eq!(resp["id"], 7);
    assert!(resp.get("error").is_none());
    assert_eq!(resp["result"]["isError"], true);
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["code"], "throttled");
    assert_eq!(payload["details"]["retryable"], true);
    assert_eq!(payload["details"]["retry_after_secs"], 5);

    handle.abort();
}

#[test]
fn parses_macos_and_linux_memory_telemetry() {
    let sysctl = "68719476736\n16384\n1\n";
    let (total, page, pressure) = parse_macos_sysctl_memory(sysctl).unwrap();
    assert_eq!(total, 68_719_476_736);
    assert_eq!(page, 16_384);
    assert_eq!(pressure, MemoryPressureLevel::Normal);

    let vm_stat = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                                   734663.
Pages active:                                1423986.
Pages inactive:                              1317173.
Pages speculative:                            124283.
Pages wired down:                             333206.
Pages purgeable:                               49067.
";
    let metrics = parse_macos_vm_stat(vm_stat, total, page, pressure).unwrap();
    assert_eq!(metrics.total_mib(), 65_536);
    assert_eq!(metrics.used_percent, 46);

    let (_, _, warn_p) = parse_macos_sysctl_memory("1024\n4096\n2\n").unwrap();
    assert_eq!(warn_p, MemoryPressureLevel::Warn);
    let (_, _, crit_p) = parse_macos_sysctl_memory("1024\n4096\n4\n").unwrap();
    assert_eq!(crit_p, MemoryPressureLevel::Critical);

    let linux =
        "MemTotal:       16384000 kB\nMemFree:         1000000 kB\nMemAvailable:    4096000 kB\n";
    assert_eq!(parse_proc_meminfo(linux).unwrap().used_percent, 75);

    let fallback = "MemTotal:       1000000 kB\nMemFree:         100000 kB\nBuffers:          50000 kB\nCached:           50000 kB\n";
    assert_eq!(parse_proc_meminfo(fallback).unwrap().used_percent, 80);
}

#[test]
fn throttler_caches_samples_escalates_over_time_and_resets_on_recovery() {
    let origin = Instant::now();
    let offset_secs = Arc::new(AtomicU64::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let overloaded = Arc::new(AtomicBool::new(true));

    let clock_offset = Arc::clone(&offset_secs);
    let sample_calls = Arc::clone(&calls);
    let sample_overloaded = Arc::clone(&overloaded);

    let throttler = MemoryThrottler::with_sampler_and_clock(
        MemoryThrottleConfig {
            enabled: true,
            high_watermark_percent: 88,
            min_available_mib: 4096,
            respect_os_pressure: true,
            base_retry_after_secs: 5,
            max_retry_after_secs: 60,
            sample_cache_ms: 2_000,
        },
        move || {
            sample_calls.fetch_add(1, Ordering::SeqCst);
            if sample_overloaded.load(Ordering::SeqCst) {
                make_metrics(6_400, MemoryPressureLevel::Normal)
            } else {
                make_metrics(32_000, MemoryPressureLevel::Normal)
            }
        },
        move || origin + Duration::from_secs(clock_offset.load(Ordering::SeqCst)),
    );

    assert_eq!(throttler.check("bridge_post").unwrap().retry_after_secs, 5);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Within 2s TTL: cached, no extra sampler call, heavy tool gets 2x hint.
    offset_secs.store(1, Ordering::SeqCst);
    assert_eq!(
        throttler.check("bridge_verify").unwrap().retry_after_secs,
        10
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(throttler.check("bridge_lock_release").is_none());

    // Sustained overload escalates smoothly and caps at max_retry_after_secs.
    offset_secs.store(16, Ordering::SeqCst);
    assert_eq!(throttler.check("bridge_post").unwrap().retry_after_secs, 10);
    offset_secs.store(60, Ordering::SeqCst);
    assert_eq!(throttler.check("bridge_post").unwrap().retry_after_secs, 60);

    // Recovery resets escalation so subsequent overload starts back at 5s.
    overloaded.store(false, Ordering::SeqCst);
    offset_secs.store(63, Ordering::SeqCst);
    assert!(throttler.check("bridge_post").is_none());

    overloaded.store(true, Ordering::SeqCst);
    offset_secs.store(66, Ordering::SeqCst);
    assert_eq!(throttler.check("bridge_post").unwrap().retry_after_secs, 5);
}
