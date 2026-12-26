//! Integration tests for RBAC (`ReadOnly` write rejection) and dev-no-auth fallback.

mod common;

use std::sync::Arc;

use collab_core::{AgentRole, CollabStore};
use collab_mcp::McpState;
use common::{MockStore, call_tool, make_caller, spawn_mcp_server};
use serde_json::json;

#[tokio::test]
async fn readonly_caller_rejected_on_all_writes_and_allowed_on_reads() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn CollabStore>));
    let (addr, _handle) = spawn_mcp_server(
        state,
        Some(make_caller("observer-bot", AgentRole::ReadOnly)),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let write_calls = [
        ("collab_register", json!({})),
        ("collab_project_upsert", json!({ "slug": "x", "name": "X" })),
        (
            "collab_item_create",
            json!({ "project_slug": "x", "title": "T", "kind": "task" }),
        ),
        ("collab_claim", json!({ "item_id": "item-1" })),
        ("collab_release", json!({ "item_id": "item-1" })),
        (
            "collab_review_submit",
            json!({
                "item_id": "item-1",
                "head_sha": "abc",
                "verdict": "approved",
                "summary": "ok"
            }),
        ),
        (
            "collab_lock_acquire",
            json!({ "project_slug": "x", "resource": "merge" }),
        ),
        (
            "collab_lock_release",
            json!({ "project_slug": "x", "resource": "merge" }),
        ),
        (
            "collab_post",
            json!({ "project_slug": "x", "channel": "general", "body": "hi" }),
        ),
        ("collab_github_sync", json!({ "project_slug": "x" })),
        (
            "collab_thread_create",
            json!({ "project_slug": "x", "title": "T" }),
        ),
        (
            "collab_thread_update",
            json!({ "thread_id": "thr-1", "pinned": true }),
        ),
    ];

    for (tool_name, args) in write_calls {
        let (is_err, payload) = call_tool(&client, &base, tool_name, args).await.unwrap();
        assert!(is_err, "ReadOnly caller must fail on {tool_name}");
        assert_eq!(
            payload["code"], "forbidden",
            "expected forbidden on {tool_name}"
        );
    }

    for (read_tool, args) in [
        ("collab_who", json!({})),
        ("collab_item_list", json!({})),
        ("collab_review_queue", json!({})),
        ("collab_read", json!({})),
        ("collab_thread_list", json!({})),
    ] {
        let (is_err, _) = call_tool(&client, &base, read_tool, args).await.unwrap();
        assert!(!is_err, "ReadOnly caller should succeed on {read_tool}");
    }
}

#[tokio::test]
async fn dev_no_auth_defaults_caller_to_anonymous_agent() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(store));
    let (addr, _handle) = spawn_mcp_server(state, None).await.unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, item) = call_tool(
        &client,
        &base,
        "collab_item_create",
        json!({ "project_slug": "collab", "title": "Default caller", "kind": "task" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(item["author_id"], "anonymous");

    let (is_err, claimed) = call_tool(
        &client,
        &base,
        "collab_claim",
        json!({ "item_id": item["id"].as_str().unwrap() }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(claimed["assignee_id"], "anonymous");
}
