//! Integration tests for MCP HTTP protocol, all 21 tool schemas, and core tool workflows.

mod common;

use std::sync::Arc;

use collab_core::AgentRole;
use collab_mcp::{BridgeHooks, MCP_PROTOCOL_VERSION, MCP_SESSION_HEADER, McpState};
use common::{MockStore, RecordingHooks, call_tool, make_caller, spawn_mcp_server};
use serde_json::{Value, json};

#[tokio::test]
async fn initialize_ping_notifications_and_session_lifecycle() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(store));
    let (addr, _handle) = spawn_mcp_server(Arc::clone(&state), None).await.unwrap();
    let client = reqwest::Client::new();
    let url = format!("http://{addr}/mcp");

    let init_resp = client
        .post(&url)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": MCP_PROTOCOL_VERSION }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(init_resp.status(), reqwest::StatusCode::OK);
    let session_id = init_resp
        .headers()
        .get(MCP_SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("Mcp-Session-Id header missing")
        .to_string();
    assert!(state.has_session(&session_id));

    let body: Value = init_resp.json().await.unwrap();
    assert_eq!(body["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
    assert_eq!(body["result"]["capabilities"], json!({ "tools": {} }));
    assert_eq!(body["result"]["serverInfo"]["name"], "collab");
    assert_eq!(body["result"]["serverInfo"]["version"], "0.1.0");

    let notif_resp = client
        .post(&url)
        .header(MCP_SESSION_HEADER, &session_id)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();
    assert_eq!(notif_resp.status(), reqwest::StatusCode::ACCEPTED);

    let ping_resp: Value = client
        .post(&url)
        .header(MCP_SESSION_HEADER, &session_id)
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ping_resp["result"], json!({}));

    let bad_json: Value = client
        .post(&url)
        .body("{not valid json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bad_json["error"]["code"], -32700);

    let unknown_method: Value = client
        .post(&url)
        .json(&json!({ "jsonrpc": "2.0", "id": 3, "method": "nope/foo" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unknown_method["error"]["code"], -32601);

    let unknown_tool: Value = client
        .post(&url)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "nonexistent_tool", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unknown_tool["error"]["code"], -32602);

    let del_resp = client
        .delete(&url)
        .header(MCP_SESSION_HEADER, &session_id)
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), reqwest::StatusCode::NO_CONTENT);
    assert!(!state.has_session(&session_id));
}

#[tokio::test]
async fn tools_list_exposes_all_21_valid_strict_schemas() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(store));
    let (addr, _handle) = spawn_mcp_server(state, None).await.unwrap();
    let client = reqwest::Client::new();

    let resp: Value = client
        .post(format!("http://{addr}/mcp"))
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let tools = resp["result"]["tools"]
        .as_array()
        .expect("tools array missing");
    assert_eq!(tools.len(), 21);

    let expected = [
        "collab_register",
        "collab_who",
        "collab_project_upsert",
        "collab_project_get",
        "collab_item_create",
        "collab_item_list",
        "collab_item_get",
        "collab_claim",
        "collab_release",
        "collab_review_submit",
        "collab_review_queue",
        "collab_lock_acquire",
        "collab_lock_release",
        "collab_post",
        "collab_read",
        "collab_wait",
        "collab_github_sync",
        "collab_thread_create",
        "collab_thread_list",
        "collab_thread_get",
        "collab_thread_update",
    ];
    for name in expected {
        assert!(
            tools.iter().any(|t| t["name"].as_str() == Some(name)),
            "missing tool {name}"
        );
    }

    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert_ne!(tool["description"].as_str().unwrap().trim(), "");
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object", "tool {name} schema not object");
        assert_eq!(
            schema["additionalProperties"], false,
            "tool {name} must reject unknown properties"
        );
        let props = schema["properties"].as_object().expect("properties object");
        let required = schema["required"].as_array().expect("required array");
        for req_field in required {
            let key = req_field.as_str().expect("required entry string");
            assert!(
                props.contains_key(key),
                "tool {name} requires unknown property '{key}'"
            );
        }
    }
}

#[tokio::test]
async fn claims_locks_and_who_workflow() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(store));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("claude-opus", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, agent) = call_tool(
        &client,
        &base,
        "collab_register",
        json!({ "model": "claude-opus-4-6", "environment": "claude-code", "capabilities": ["rust"] }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(agent["agent_id"], "claude-opus");

    let (is_err, item) = call_tool(
        &client,
        &base,
        "collab_item_create",
        json!({ "project_slug": "penny", "title": "Fix OMS", "kind": "task", "priority": "P1" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let item_id = item["id"].as_str().unwrap().to_string();

    let (is_err, claimed) = call_tool(
        &client,
        &base,
        "collab_claim",
        json!({ "item_id": item_id, "note": "working on OMS" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(claimed["assignee_id"], "claude-opus");

    let (is_err, conflict) = call_tool(
        &client,
        &base,
        "collab_claim",
        json!({ "item_id": item_id, "agent_id": "other-agent" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(conflict["code"], "already_claimed");
    assert_eq!(conflict["details"]["holder"], "claude-opus");

    let (is_err, lock) = call_tool(
        &client,
        &base,
        "collab_lock_acquire",
        json!({ "project_slug": "penny", "resource": "main-merge", "reason": "landing PR" }),
    )
    .await
    .unwrap();
    assert!(!is_err && lock["holder_id"] == "claude-opus");

    let (is_err, who) = call_tool(
        &client,
        &base,
        "collab_who",
        json!({ "project_slug": "penny" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(who["agents"].as_array().unwrap().len(), 1);
    assert_eq!(who["active_claims"].as_array().unwrap().len(), 1);
    assert_eq!(who["active_locks"].as_array().unwrap().len(), 1);

    let (is_err, released_item) = call_tool(
        &client,
        &base,
        "collab_release",
        json!({ "item_id": item_id, "next_status": "merged" }),
    )
    .await
    .unwrap();
    assert!(!is_err && released_item["status"] == "merged");

    let (is_err, released_lock) = call_tool(
        &client,
        &base,
        "collab_lock_release",
        json!({ "project_slug": "penny", "resource": "main-merge" }),
    )
    .await
    .unwrap();
    assert!(!is_err && released_lock["released"] == true);

    let (is_err, items) = call_tool(
        &client,
        &base,
        "collab_item_list",
        json!({ "project_slug": "penny", "status": "merged" }),
    )
    .await
    .unwrap();
    assert!(!is_err && items["count"] == 1);
}

#[tokio::test]
async fn reviews_item_thread_and_github_post_hook() {
    let store = Arc::new(MockStore::new());
    let hooks = Arc::new(RecordingHooks::default());
    let state = Arc::new(McpState::with_hooks(
        store,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("claude-opus", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, item) = call_tool(
        &client,
        &base,
        "collab_item_create",
        json!({
            "project_slug": "penny",
            "title": "Fix order state machine",
            "kind": "pr",
            "status": "in_review",
            "author_id": "antigravity-neon",
            "author_model": "gemini-3-pro",
            "pr_number": 42,
            "head_sha": "abc1234"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let item_id = item["id"].as_str().unwrap().to_string();

    let (is_err, queue) = call_tool(
        &client,
        &base,
        "collab_review_queue",
        json!({
            "project_slug": "penny",
            "reviewer_id": "claude-opus",
            "reviewer_model": "claude-opus-4-6"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(queue["count"], 1);

    let (is_err, rev_out) = call_tool(
        &client,
        &base,
        "collab_review_submit",
        json!({
            "item_id": item_id,
            "reviewer_model": "claude-opus-4-6",
            "head_sha": "abc1234",
            "verdict": "approved",
            "summary": "Clean state transitions.",
            "post_to_github": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(rev_out["posted_to_github"], true);
    assert_eq!(
        rev_out["github_comment_url"],
        "https://github.com/org/repo/pull/42#issuecomment-1"
    );
    assert_eq!(hooks.review_calls.lock().unwrap().len(), 1);

    let (is_err, _) = call_tool(
        &client,
        &base,
        "collab_post",
        json!({
            "project_slug": "penny",
            "channel": format!("item:{item_id}"),
            "body": "@antigravity-neon LGTM!"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);

    let (is_err, fetched) = call_tool(
        &client,
        &base,
        "collab_item_get",
        json!({ "item_id": item_id }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(fetched["reviews"].as_array().unwrap().len(), 1);
    assert_eq!(fetched["messages"].as_array().unwrap().len(), 1);
}
