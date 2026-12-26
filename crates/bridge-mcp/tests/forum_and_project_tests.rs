//! Integration tests for rich project context, forum thread tools, and GitHub sync hooks.

mod common;

use std::sync::Arc;

use bridge_core::{AgentRole, thread_channel};
use bridge_mcp::{BridgeHooks, McpState};
use common::{MockStore, RecordingHooks, call_tool, make_caller, spawn_mcp_server};
use serde_json::json;

#[tokio::test]
async fn project_context_upsert_get_and_github_sync() {
    let store = Arc::new(MockStore::new());
    let hooks = Arc::new(RecordingHooks::default());
    let state = Arc::new(McpState::with_hooks(
        store,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("neon", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, project) = call_tool(
        &client,
        &base,
        "bridge_project_upsert",
        json!({
            "slug": "penny",
            "name": "Penny Trading Engine",
            "repo": "acme/penny",
            "goal": "High-integrity Rust trading engine",
            "codepaths": ["/path/to/my-app", "https://github.com/acme/my-app"],
            "conventions": "Build inside scripts/dev.sh; forbid unsafe"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(project["goal"], "High-integrity Rust trading engine");
    assert_eq!(project["codepaths"].as_array().unwrap().len(), 2);

    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_lock_acquire",
        json!({ "project_slug": "penny", "resource": "db-schema" }),
    )
    .await
    .unwrap();
    assert!(!is_err);

    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_thread_create",
        json!({ "project_slug": "penny", "title": "Bootstrap RFC" }),
    )
    .await
    .unwrap();
    assert!(!is_err);

    let (is_err, proj_ctx) = call_tool(
        &client,
        &base,
        "bridge_project_get",
        json!({ "slug": "penny" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(proj_ctx["project"]["slug"], "penny");
    assert_eq!(
        proj_ctx["project"]["conventions"],
        "Build inside scripts/dev.sh; forbid unsafe"
    );
    assert_eq!(proj_ctx["open_locks"].as_array().unwrap().len(), 1);
    assert_eq!(proj_ctx["thread_count"], 1);

    let (is_err, sync_res) = call_tool(
        &client,
        &base,
        "bridge_github_sync",
        json!({ "project_slug": "penny", "pr_numbers": [42, 43] }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(sync_res["synced"], true);
    assert_eq!(hooks.sync_calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn forum_threads_create_reply_update_list_and_read() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(store));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("neon", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, thread) = call_tool(
        &client,
        &base,
        "bridge_thread_create",
        json!({
            "project_slug": "penny",
            "title": "D99: Execution Router RFC",
            "body": "Proposal for deterministic fill routing",
            "category": "RFCs",
            "tags": ["oms", "rfc"],
            "pinned": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let thread_id = thread["id"].as_str().unwrap().to_string();
    assert_eq!(thread["category"], "rfcs");

    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_post",
        json!({
            "project_slug": "penny",
            "channel": thread_channel(&thread_id),
            "body": "Looks great to me!"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);

    let (is_err, thread_get) = call_tool(
        &client,
        &base,
        "bridge_thread_get",
        json!({ "thread_id": thread_id }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(thread_get["replies"].as_array().unwrap().len(), 1);
    assert_eq!(thread_get["thread"]["reply_count"], 1);

    let (is_err, updated) = call_tool(
        &client,
        &base,
        "bridge_thread_update",
        json!({ "thread_id": thread_id, "locked": true, "tags": ["oms", "rfc", "decided"] }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(updated["locked"], true);

    // Replying to a locked thread returns forbidden error cleanly
    let (is_err, locked_err) = call_tool(
        &client,
        &base,
        "bridge_post",
        json!({
            "project_slug": "penny",
            "channel": thread_channel(&thread_id),
            "body": "late reply"
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(locked_err["code"], "forbidden");

    let (is_err, listed) = call_tool(
        &client,
        &base,
        "bridge_thread_list",
        json!({ "project_slug": "penny", "tag": "decided" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(listed["count"], 1);

    let (is_err, read_msgs) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "project_slug": "penny", "since_seq": 0 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(read_msgs["count"], 1);
}
