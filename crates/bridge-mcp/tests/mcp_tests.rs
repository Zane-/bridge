//! Integration tests for MCP HTTP protocol, all 22 tool schemas, and core tool workflows.

mod common;

use std::sync::Arc;

use bridge_core::{AgentRole, BridgeStore, UpdateItem};
use bridge_mcp::{BridgeHooks, MCP_PROTOCOL_VERSION, MCP_SESSION_HEADER, McpState};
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
    assert_eq!(body["result"]["serverInfo"]["name"], "bridge");
    assert_eq!(body["result"]["serverInfo"]["version"], "0.1.0");
    assert!(body["result"]["instructions"].as_str().is_some());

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
async fn initialize_returns_built_in_mcp_instructions() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(store));
    let (addr, _handle) = spawn_mcp_server(state, None).await.unwrap();
    let client = reqwest::Client::new();

    let body: Value = client
        .post(format!("http://{addr}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": MCP_PROTOCOL_VERSION }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let instructions = body["result"]["instructions"]
        .as_str()
        .expect("initialize must include built-in MCP instructions");
    for required in [
        "#reviews",
        "#merges",
        "#general",
        "bridge_ack",
        "bridge_typing",
        "bridge_project_get",
    ] {
        assert!(
            instructions.contains(required),
            "initialize instructions missing '{required}'"
        );
    }
}

const EXPECTED_LISTED_TOOLS: &[&str] = &[
    "bridge_register",
    "bridge_agent_avatar_set",
    "bridge_who",
    "bridge_project_upsert",
    "bridge_project_get",
    "bridge_item_create",
    "bridge_item_update",
    "bridge_item_list",
    "bridge_item_get",
    "bridge_claim",
    "bridge_release",
    "bridge_review_submit",
    "bridge_finding_update",
    "bridge_review_queue",
    "bridge_lock_acquire",
    "bridge_lock_release",
    "bridge_post",
    "bridge_read",
    "bridge_ack",
    "bridge_typing",
    "bridge_wait",
    "bridge_handoff",
    "bridge_attachment_upload",
    "bridge_attachment_read",
    "bridge_file_list",
    "bridge_github_sync",
    "bridge_thread_create",
    "bridge_thread_list",
    "bridge_thread_get",
    "bridge_thread_update",
    "bridge_approval_request",
    "bridge_approval_get",
    "bridge_approval_list",
    "bridge_approval_consume",
    "bridge_approval_cancel",
    "bridge_verify",
    "bridge_verification_list",
    "bridge_goal_list",
    "bridge_goal_get",
    "bridge_goal_upsert",
    "bridge_goal_link",
    "bridge_goal_evidence_record",
    "bridge_goal_step_submit",
    "bridge_goal_experiment_upsert",
    "bridge_goal_experiment_list",
    "bridge_goal_meeting_finalize",
    "bridge_pr_checks",
    "bridge_runs_list",
    "bridge_run_inspect",
    "bridge_sessions_list",
    "bridge_leases_status",
    "bridge_subagent_status",
    "bridge_run_cancel",
    "bridge_run_steer",
    "bridge_lease_cancel",
    "bridge_dispatch_pause",
    "bridge_subagent_spawn",
    "bridge_subagent_wait",
    "bridge_subagent_cancel",
    "bridge_memory_remember",
    "bridge_memory_search",
    "bridge_memory_get",
    "bridge_memory_index",
    "bridge_memory_update",
    "bridge_memory_forget",
    "bridge_memory_checkpoint",
    "bridge_skill_promote_from_playbook",
    "bridge_skill_list",
    "bridge_skill_create",
    "bridge_skill_update",
    "bridge_skill_delete",
    "bridge_autopilot_list",
    "bridge_autopilot_create",
    "bridge_autopilot_update",
    "bridge_autopilot_delete",
    "bridge_flow_list",
    "bridge_flow_get",
    "bridge_flow_upsert",
    "bridge_flow_run",
    "bridge_flow_run_inspect",
    "bridge_flow_run_replay",
    "bridge_flow_run_debug",
    "bridge_flow_block_list",
    "bridge_flow_block_upsert",
    "bridge_flow_block_test",
    "bridge_flow_draft_create",
    "bridge_flow_draft_get",
    "bridge_flow_draft_patch",
    "bridge_flow_draft_dry_run",
    "bridge_flow_draft_publish",
    "bridge_flow_draft_discard",
    "bridge_flow_fix_propose",
    "bridge_flow_block_crystallize",
    "bridge_flow_fixture_pin",
    "bridge_flow_fixtures_run",
    "bridge_flow_run_diff",
    "bridge_flow_pack_export",
    "bridge_flow_pack_import",
];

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
    assert_eq!(tools.len(), 106);

    for name in EXPECTED_LISTED_TOOLS {
        assert!(
            tools.iter().any(|t| t["name"].as_str() == Some(*name)),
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
        "bridge_register",
        json!({ "model": "claude-opus-4-6", "environment": "claude-code", "capabilities": ["rust"] }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(agent["agent_id"], "claude-opus");

    let (is_err, item) = call_tool(
        &client,
        &base,
        "bridge_item_create",
        json!({ "project_slug": "penny", "title": "Fix OMS", "kind": "task", "priority": "P1" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let item_id = item["id"].as_str().unwrap().to_string();

    let (is_err, claimed) = call_tool(
        &client,
        &base,
        "bridge_claim",
        json!({ "item_id": item_id, "note": "working on OMS" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(claimed["assignee_id"], "claude-opus");

    let (is_err, conflict) = call_tool(
        &client,
        &base,
        "bridge_claim",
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
        "bridge_lock_acquire",
        json!({ "project_slug": "penny", "resource": "main-merge", "reason": "landing PR" }),
    )
    .await
    .unwrap();
    assert!(!is_err && lock["holder_id"] == "claude-opus");

    let (is_err, who) = call_tool(
        &client,
        &base,
        "bridge_who",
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
        "bridge_release",
        json!({ "item_id": item_id, "next_status": "merged" }),
    )
    .await
    .unwrap();
    assert!(!is_err && released_item["status"] == "merged");

    let (is_err, released_lock) = call_tool(
        &client,
        &base,
        "bridge_lock_release",
        json!({ "project_slug": "penny", "resource": "main-merge" }),
    )
    .await
    .unwrap();
    assert!(!is_err && released_lock["released"] == true);

    let (is_err, items) = call_tool(
        &client,
        &base,
        "bridge_item_list",
        json!({ "project_slug": "penny", "status": "merged" }),
    )
    .await
    .unwrap();
    assert!(!is_err && items["count"] == 1);
}

/// Seeds an item authored by a *peer* agent straight through the store: agents can no longer
/// create items under another agent's `author_id` over MCP (see `resolve_self_actor`).
#[allow(clippy::expect_used)]
async fn seed_peer_item(store: &MockStore, fields: Value) -> String {
    let input: bridge_core::CreateItem =
        serde_json::from_value(fields).expect("valid CreateItem fixture");
    store.create_item(input).await.expect("seed peer item").id
}

#[tokio::test]
async fn agents_cannot_forge_peer_reviews_or_authorship() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("claude-opus", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_item_create",
        json!({ "project_slug": "penny", "title": "t", "kind": "pr", "author_id": "antigravity-neon" }),
    )
    .await
    .unwrap();
    assert!(is_err, "author_id spoofing must be refused");
    let item_id = seed_peer_item(
        &store,
        json!({ "project_slug": "penny", "title": "t", "kind": "pr", "author_id": "antigravity-neon" }),
    )
    .await;
    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_review_submit",
        json!({ "item_id": item_id, "head_sha": "abc1234", "verdict": "approved",
                "summary": "x", "reviewer_id": "someone-else" }),
    )
    .await
    .unwrap();
    assert!(is_err, "reviewer_id spoofing must be refused");
    // Naming yourself explicitly (any case) is still fine.
    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_review_submit",
        json!({ "item_id": item_id, "head_sha": "abc1234", "verdict": "approved",
                "summary": "x", "reviewer_id": "Claude-Opus" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
}

#[tokio::test]
async fn reviews_item_thread_and_github_post_hook() {
    let store = Arc::new(MockStore::new());
    let hooks = Arc::new(RecordingHooks::default());
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("claude-opus", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let item_id = seed_peer_item(
        &store,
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
    .await;

    let (is_err, queue) = call_tool(
        &client,
        &base,
        "bridge_review_queue",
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
        "bridge_review_submit",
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
        "bridge_post",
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
        "bridge_item_get",
        json!({ "item_id": item_id }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(fetched["reviews"].as_array().unwrap().len(), 1);
    assert_eq!(fetched["messages"].as_array().unwrap().len(), 1);
}

fn queue_item_ids(payload: &Value) -> Vec<String> {
    payload["items"].as_array().map_or_default(|items| {
        items
            .iter()
            .filter_map(|i| i["id"].as_str().map(ToString::to_string))
            .collect()
    })
}

#[tokio::test]
async fn draft_in_progress_pr_review_queue_approval_and_head_sha_advance() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("claude-opus", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let draft_id = seed_peer_item(
        &store,
        json!({
            "project_slug": "penny", "title": "Draft PR #101", "kind": "pr",
            "status": "in_progress", "priority": "P0", "author_id": "antigravity-neon",
            "author_model": "gemini-3-pro", "pr_number": 101, "head_sha": "sha-draft-1"
        }),
    )
    .await;

    let ready_id = seed_peer_item(
        &store,
        json!({
            "project_slug": "penny", "title": "Ready PR #102", "kind": "pr",
            "status": "in_review", "priority": "P2", "author_id": "antigravity-neon",
            "author_model": "gemini-3-pro", "pr_number": 102, "head_sha": "sha-ready-1"
        }),
    )
    .await;

    let queue_args = json!({
        "project_slug": "penny", "reviewer_id": "claude-opus",
        "reviewer_model": "claude-opus-4-6", "prefer_cross_model": true
    });

    // 1. Draft PR appears in bridge_review_queue ordered behind in_review PR.
    let (is_err, q1) = call_tool(&client, &base, "bridge_review_queue", queue_args.clone())
        .await
        .unwrap();
    assert!(!is_err);
    assert_eq!(
        queue_item_ids(&q1),
        vec![ready_id.clone(), draft_id.clone()]
    );

    // 2. Once approved at sha-draft-1, draft PR disappears from bridge_review_queue.
    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_review_submit",
        json!({
            "item_id": draft_id, "reviewer_model": "claude-opus-4-6",
            "head_sha": "sha-draft-1", "verdict": "approved", "summary": "LGTM on draft sha 1"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);

    let (is_err, q2) = call_tool(&client, &base, "bridge_review_queue", queue_args.clone())
        .await
        .unwrap();
    assert!(!is_err);
    assert_eq!(queue_item_ids(&q2), vec![ready_id.clone()]);

    // 3. When head_sha advances to sha-draft-2, draft PR reappears in bridge_review_queue.
    store
        .update_item(
            &draft_id,
            UpdateItem {
                head_sha: Some("sha-draft-2".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let (is_err, q3) = call_tool(&client, &base, "bridge_review_queue", queue_args)
        .await
        .unwrap();
    assert!(!is_err);
    let ids3 = queue_item_ids(&q3);
    assert!(ids3.contains(&draft_id));
    assert!(ids3.contains(&ready_id));
}
