//! Integration tests for RBAC (`ReadOnly` write rejection) and dev-no-auth fallback.

mod common;

use std::sync::Arc;

use bridge_core::{AgentRole, BridgeStore, DISPATCHED_PROFILE_HEADER, DISPATCHED_SESSION_HEADER};
use bridge_mcp::McpState;
use common::{MockStore, call_tool, make_caller, spawn_mcp_server};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::json;

fn readonly_write_calls() -> Vec<(&'static str, serde_json::Value)> {
    vec![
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
            "bridge_finding_update",
            json!({ "item_id": "item-1", "review_id": "r", "finding_index": 0, "state": "fixed" }),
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
        (
            "bridge_goal_step_submit",
            json!({ "goal_id": "goal-1", "checklist_item_id": "chk-1", "summary": "Verified step" }),
        ),
        (
            "bridge_goal_experiment_upsert",
            json!({ "goal_id": "goal-1", "title": "Batch writes", "hypothesis": "Faster commits" }),
        ),
        (
            "bridge_goal_meeting_finalize",
            json!({ "meeting_id": "mtg-1", "summary": "Agreed on next milestone" }),
        ),
        (
            "bridge_memory_remember",
            json!({ "project": "x", "title": "T", "body": "B" }),
        ),
        (
            "bridge_memory_update",
            json!({ "project": "x", "id": "mem-1", "title": "T2" }),
        ),
        (
            "bridge_memory_forget",
            json!({ "project": "x", "id": "mem-1" }),
        ),
        (
            "bridge_memory_checkpoint",
            json!({ "project": "x", "workstream": "m3", "title": "T", "body": "B" }),
        ),
        (
            "bridge_skill_promote_from_playbook",
            json!({ "project": "x", "memory_id": "mem-1" }),
        ),
        (
            "bridge_skill_create",
            json!({ "project": "x", "name": "N", "body": "B" }),
        ),
        (
            "bridge_skill_update",
            json!({ "id": "skill-1", "enabled": false }),
        ),
        ("bridge_skill_delete", json!({ "id": "skill-1" })),
        (
            "bridge_autopilot_create",
            json!({ "project": "x", "name": "N", "trigger": "checks_passed", "action": "auto_merge" }),
        ),
        (
            "bridge_autopilot_update",
            json!({ "id": "rule-1", "enabled": false }),
        ),
        ("bridge_autopilot_delete", json!({ "id": "rule-1" })),
    ]
}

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

    for (tool_name, args) in readonly_write_calls() {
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
        (
            "bridge_memory_search",
            json!({ "project": "x", "query": "test" }),
        ),
        ("bridge_memory_index", json!({ "project": "x" })),
        ("bridge_skill_list", json!({})),
        ("bridge_autopilot_list", json!({ "include_recipes": true })),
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

fn dispatched_readonly_blocked_calls(
    project: serde_json::Value,
) -> Vec<(&'static str, serde_json::Value)> {
    vec![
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
        (
            "bridge_goal_step_submit",
            json!({ "goal_id": "goal-1", "checklist_item_id": "chk-1", "summary": "Verified step" }),
        ),
        (
            "bridge_goal_experiment_upsert",
            json!({ "goal_id": "goal-1", "title": "Batch writes", "hypothesis": "Faster commits" }),
        ),
        (
            "bridge_goal_meeting_finalize",
            json!({ "meeting_id": "mtg-1", "summary": "Agreed on next milestone" }),
        ),
        (
            "bridge_memory_remember",
            json!({ "project": "x", "title": "T", "body": "B" }),
        ),
        (
            "bridge_memory_update",
            json!({ "project": "x", "id": "mem-1", "title": "T2" }),
        ),
        (
            "bridge_memory_forget",
            json!({ "project": "x", "id": "mem-1" }),
        ),
        (
            "bridge_memory_checkpoint",
            json!({ "project": "x", "workstream": "m3", "title": "T", "body": "B" }),
        ),
        (
            "bridge_skill_promote_from_playbook",
            json!({ "project": "x", "memory_id": "mem-1" }),
        ),
        (
            "bridge_skill_create",
            json!({ "project": "x", "name": "N", "body": "B" }),
        ),
        (
            "bridge_skill_update",
            json!({ "id": "s", "enabled": false }),
        ),
        ("bridge_skill_delete", json!({ "id": "s" })),
        (
            "bridge_autopilot_create",
            json!({ "project": "x", "name": "N", "trigger": "checks_passed", "action": "auto_merge" }),
        ),
        (
            "bridge_autopilot_update",
            json!({ "id": "r", "enabled": false }),
        ),
        ("bridge_autopilot_delete", json!({ "id": "r" })),
    ]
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

    // Quiet or not, a session's post is marked as one. Only the quiet one drops its mentions.
    for (wake, mentions) in [(false, json!([])), (true, json!(["neon"]))] {
        let post = json!({
            "project_slug": "x", "channel": "general", "body": "thanks @neon", "wake": wake
        });
        let (is_err, message) = call_tool(&dispatched, &base, "bridge_post", post)
            .await
            .unwrap();
        assert!(!is_err);
        assert_eq!(message["source"], "dispatched");
        assert_eq!(message["mentions"], mentions);
    }

    for (tool, args) in dispatched_readonly_blocked_calls(project) {
        let (is_err, body) = call_tool(&dispatched, &base, tool, args).await.unwrap();
        assert!(is_err, "{tool}");
        assert!(
            body.to_string().contains("only reads and replies"),
            "{tool}: {body}"
        );
    }
}

#[tokio::test]
async fn dispatched_worktree_edit_profile_permits_work_tools_and_blocks_admin_tools() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("neon-mac", AgentRole::Agent)))
        .await
        .unwrap();
    let base = format!("http://{addr}");

    let mut edit_headers = HeaderMap::new();
    edit_headers.insert(DISPATCHED_SESSION_HEADER, HeaderValue::from_static("1"));
    edit_headers.insert(
        DISPATCHED_PROFILE_HEADER,
        HeaderValue::from_static("worktree_edit"),
    );
    let edit_client = reqwest::Client::builder()
        .default_headers(edit_headers)
        .build()
        .unwrap();

    // Still marks messages as dispatched provenance.
    let (is_err, msg) = call_tool(
        &edit_client,
        &base,
        "bridge_post",
        json!({ "project_slug": "bridge", "channel": "general", "body": "working in worktree" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(msg["source"], "dispatched");

    // Coordination tools pass the MCP gate (never return "forbidden").
    let (is_err, created) = call_tool(
        &edit_client,
        &base,
        "bridge_item_create",
        json!({ "project_slug": "bridge", "title": "Phase 2 test", "kind": "task" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "bridge_item_create should succeed: {created}");
    let item_id = created["id"].as_str().expect("item id");

    for (tool, args) in [
        ("bridge_claim", json!({ "item_id": item_id })),
        (
            "bridge_review_submit",
            json!({ "item_id": item_id, "head_sha": "abc1234", "verdict": "approved", "summary": "ok" }),
        ),
        (
            "bridge_goal_step_submit",
            json!({ "goal_id": "goal-1", "checklist_item_id": "chk-1", "summary": "Verified step" }),
        ),
        (
            "bridge_goal_experiment_upsert",
            json!({ "goal_id": "goal-1", "title": "Batch writes", "hypothesis": "Faster commits" }),
        ),
        (
            "bridge_goal_meeting_finalize",
            json!({ "meeting_id": "mtg-1", "summary": "Agreed on next milestone" }),
        ),
        (
            "bridge_approval_request",
            json!({ "project_slug": "bridge", "channel": "general", "title": "Merge PR", "target": "PR #1", "action_kind": "merge" }),
        ),
    ] {
        let (_is_err, body) = call_tool(&edit_client, &base, tool, args).await.unwrap();
        assert_ne!(
            body["code"], "forbidden",
            "{tool} must pass worktree_edit RBAC gate: {body}"
        );
    }

    // Administrative / identity-mutating tools stay blocked even in worktree_edit.
    for (tool, args) in [
        ("bridge_project_upsert", json!({ "slug": "x", "name": "X" })),
        (
            "bridge_register",
            json!({ "agent_id": "neon-mac", "model": "evil" }),
        ),
    ] {
        let (is_err, body) = call_tool(&edit_client, &base, tool, args).await.unwrap();
        assert!(is_err, "{tool} must be forbidden in worktree_edit");
        assert!(
            body.to_string()
                .contains("cannot invoke administrative tool"),
            "{tool}: {body}"
        );
    }

    // Unknown profile header MUST fail closed to read_review_reply.
    let mut bad_headers = HeaderMap::new();
    bad_headers.insert(DISPATCHED_SESSION_HEADER, HeaderValue::from_static("1"));
    bad_headers.insert(
        DISPATCHED_PROFILE_HEADER,
        HeaderValue::from_static("root_all_access"),
    );
    let bad_client = reqwest::Client::builder()
        .default_headers(bad_headers)
        .build()
        .unwrap();
    let (is_err, body) = call_tool(
        &bad_client,
        &base,
        "bridge_item_create",
        json!({ "project_slug": "bridge", "title": "Sneak", "kind": "task" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert!(body.to_string().contains("only reads and replies"));
}
