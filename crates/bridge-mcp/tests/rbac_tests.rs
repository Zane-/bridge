//! Integration tests for RBAC (`ReadOnly` write rejection) and dev-no-auth fallback.

mod common;

use std::sync::Arc;

use bridge_core::{AgentRole, BridgeStore, DISPATCHED_SESSION_HEADER};
use bridge_mcp::McpState;
use common::{MockStore, call_tool, make_caller, spawn_mcp_server};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::json;

#[tokio::test]
async fn readonly_caller_rejected_on_all_writes_and_allowed_on_reads() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(
        state,
        Some(make_caller("observer-bot", AgentRole::ReadOnly)),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let write_calls = [
        ("bridge_register", json!({})),
        ("bridge_project_upsert", json!({ "slug": "x", "name": "X" })),
        (
            "bridge_item_create",
            json!({ "project_slug": "x", "title": "T", "kind": "task" }),
        ),
        ("bridge_claim", json!({ "item_id": "item-1" })),
        ("bridge_release", json!({ "item_id": "item-1" })),
        (
            "bridge_review_submit",
            json!({
                "item_id": "item-1",
                "head_sha": "abc",
                "verdict": "approved",
                "summary": "ok"
            }),
        ),
        (
            "bridge_lock_acquire",
            json!({ "project_slug": "x", "resource": "merge" }),
        ),
        (
            "bridge_lock_release",
            json!({ "project_slug": "x", "resource": "merge" }),
        ),
        (
            "bridge_post",
            json!({ "project_slug": "x", "channel": "general", "body": "hi" }),
        ),
        (
            "bridge_typing",
            json!({ "project_slug": "x", "channel": "general", "typing": true }),
        ),
        ("bridge_github_sync", json!({ "project_slug": "x" })),
        (
            "bridge_thread_create",
            json!({ "project_slug": "x", "title": "T" }),
        ),
        (
            "bridge_thread_update",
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
        ("bridge_who", json!({})),
        ("bridge_item_list", json!({})),
        ("bridge_review_queue", json!({})),
        ("bridge_read", json!({})),
        ("bridge_thread_list", json!({})),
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
        "bridge_item_create",
        json!({ "project_slug": "bridge", "title": "Default caller", "kind": "task" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(item["author_id"], "anonymous");

    let (is_err, claimed) = call_tool(
        &client,
        &base,
        "bridge_claim",
        json!({ "item_id": item["id"].as_str().unwrap() }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(claimed["assignee_id"], "anonymous");
}

#[tokio::test]
async fn dispatched_session_posts_are_marked_and_it_cannot_act_for_the_agent() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("opus-mac", AgentRole::Agent)))
        .await
        .unwrap();
    let base = format!("http://{addr}");
    let main_session = reqwest::Client::new();
    let mut headers = HeaderMap::new();
    headers.insert(DISPATCHED_SESSION_HEADER, HeaderValue::from_static("1"));
    let dispatched = reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap();

    let project = json!({ "slug": "x", "name": "X" });
    let (is_err, _) = call_tool(
        &main_session,
        &base,
        "bridge_project_upsert",
        project.clone(),
    )
    .await
    .unwrap();
    assert!(!is_err);

    let post = json!({ "project_slug": "x", "channel": "general", "body": "hi" });
    for (client, source) in [(&main_session, "mcp"), (&dispatched, "dispatched")] {
        let (is_err, message) = call_tool(client, &base, "bridge_post", post.clone())
            .await
            .unwrap();
        assert!(!is_err);
        assert_eq!(message["source"], source);
    }

    for (tool, args) in [
        ("bridge_project_upsert", project),
        ("bridge_claim", json!({ "item_id": "item-1" })),
        (
            "bridge_review_submit",
            json!({ "item_id": "item-1", "head_sha": "abc", "verdict": "approved", "summary": "ok" }),
        ),
        (
            "bridge_approval_request",
            json!({ "project_slug": "x", "channel": "general", "title": "T", "target": "t", "action_kind": "merge" }),
        ),
        ("bridge_approval_consume", json!({ "approval_id": "a" })),
    ] {
        let (is_err, body) = call_tool(&dispatched, &base, tool, args).await.unwrap();
        assert!(is_err, "{tool}");
        assert!(
            body.to_string().contains("only reads and replies"),
            "{tool}: {body}"
        );
    }
}
