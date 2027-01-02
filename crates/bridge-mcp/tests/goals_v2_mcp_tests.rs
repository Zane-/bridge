//! Integration tests for Goals v2 MCP ergonomics:
//! - `needs_human` on `bridge_item_create` and `bridge_item_update`
//! - `steering_focus` & `clear_steering_focus` admin-only RBAC on `bridge_goal_upsert`
//! - live `turns_used_today`, `turns_by_agent`, and `steering_focus` on `bridge_goal_get`
//! - strict tool schemas and agent-facing documentation strings.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use bridge_core::{
    AddGoalLink, AgentRole, BridgeStore, ClaimDispatch, CompleteDispatchRun, CreateGoal,
    DispatchRunState, GoalChecklistItem, GoalDirection, GoalKind, GoalLinkKind, GoalStatus,
    HubEvent, MAX_GOAL_STEERING_FOCUS_CHARS, MessageSource, PermissionProfile, SessionState,
    UpsertProject, thread_channel,
};
use bridge_mcp::McpState;
use bridge_store::SqliteStore;
use common::{call_tool, make_caller, spawn_mcp_server};
use serde_json::{Value, json};

async fn sqlite_store_with_project(slug: &str) -> Arc<SqliteStore> {
    let store = Arc::new(SqliteStore::open_in_memory().expect("open sqlite db"));
    store
        .upsert_project(UpsertProject {
            slug: slug.to_string(),
            name: format!("Project {slug}"),
            repo: None,
            default_branch: None,
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .expect("upsert project");
    store
}

async fn seed_numeric_goal(
    store: &SqliteStore,
    project_slug: &str,
    status: GoalStatus,
    title: &str,
) -> bridge_core::Goal {
    store
        .create_goal(CreateGoal {
            project_slug: project_slug.to_string(),
            title: title.to_string(),
            statement: "Improve latency cleanly.".to_string(),
            kind: GoalKind::Numeric,
            status: Some(status),
            metric_name: Some("p95 latency".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".to_string()),
            baseline_value: Some(400.0),
            target_value: Some(40.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(20),
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "hub-owner".to_string(),
        })
        .await
        .expect("create numeric goal")
}

async fn record_dispatch_run(
    store: &SqliteStore,
    project_slug: &str,
    agent_id: &str,
    scope: &str,
    trigger_seq: i64,
    state: DispatchRunState,
) {
    let claimed = store
        .claim_dispatch(ClaimDispatch {
            agent_id: agent_id.to_string(),
            project_slug: project_slug.to_string(),
            scope_key: scope.to_string(),
            reply_channel: scope.to_string(),
            runtime: "mock".to_string(),
            cwd: "/tmp".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            preassigned_session_id: None,
            trigger_seq,
            trigger_source: MessageSource::Web,
            trigger_author_id: "hub-owner".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-1".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await
        .expect("claim dispatch");
    assert!(claimed.claimed, "claim failed: {:?}", claimed.reason);
    let run = claimed.run.expect("claimed run");
    store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run.id,
            run_state: state,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(trigger_seq),
            human_triggered: true,
            summary: None,
            error: None,
            expected_agent_id: Some(agent_id.to_string()),
            expected_worker_id: Some("worker-1".to_string()),
            worktree_branch: None,
            usage: None,
        })
        .await
        .expect("complete dispatch run");
}

#[tokio::test]
async fn mcp_schemas_and_descriptions_expose_needs_human_and_goal_v2_docs() {
    let store = sqlite_store_with_project("alpha").await;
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
    let tools = resp["result"]["tools"].as_array().expect("tools list");
    let find_tool = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"].as_str() == Some(name))
            .expect("expected MCP tool definition")
    };

    for name in ["bridge_item_create", "bridge_item_update"] {
        let prop = &find_tool(name)["inputSchema"]["properties"]["needs_human"];
        assert_eq!(prop["type"], "boolean", "{name}.needs_human type");
        assert!(
            prop["description"]
                .as_str()
                .unwrap_or("")
                .contains("Your Turn"),
            "{name}.needs_human description: {prop}"
        );
    }

    let upsert_props = &find_tool("bridge_goal_upsert")["inputSchema"]["properties"];
    assert_eq!(upsert_props["steering_focus"]["type"], "string");
    assert_eq!(
        upsert_props["steering_focus"]["maxLength"],
        MAX_GOAL_STEERING_FOCUS_CHARS
    );
    assert_eq!(upsert_props["clear_steering_focus"]["type"], "boolean");

    let get_desc = find_tool("bridge_goal_get")["description"]
        .as_str()
        .expect("bridge_goal_get description");
    for token in ["steering_focus", "turns_used_today", "turns_by_agent"] {
        assert!(
            get_desc.contains(token),
            "bridge_goal_get description missing '{token}': {get_desc}"
        );
    }

    let link_desc = find_tool("bridge_goal_link")["description"]
        .as_str()
        .expect("bridge_goal_link description");
    for token in ["checklist_item_id", "bridge_goal_step_submit"] {
        assert!(
            link_desc.contains(token),
            "bridge_goal_link description missing '{token}': {link_desc}"
        );
    }
}

#[tokio::test]
async fn item_create_and_update_toggle_needs_human_flag() {
    let store = sqlite_store_with_project("alpha").await;
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("agent-alpha", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, created) = call_tool(
        &client,
        &base,
        "bridge_item_create",
        json!({
            "project_slug": "alpha",
            "title": "Verify hardware sensor calibration",
            "kind": "task",
            "needs_human": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "create with needs_human failed: {created}");
    assert_eq!(created["needs_human"], true);
    let item_id = created["id"].as_str().expect("item id").to_string();

    let (is_err, default_item) = call_tool(
        &client,
        &base,
        "bridge_item_create",
        json!({
            "project_slug": "alpha",
            "title": "Automated unit test pass",
            "kind": "task"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "create default item failed: {default_item}");
    assert_eq!(default_item["needs_human"], false);

    let (is_err, cleared) = call_tool(
        &client,
        &base,
        "bridge_item_update",
        json!({
            "item_id": item_id,
            "needs_human": false
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "update needs_human=false failed: {cleared}");
    assert_eq!(cleared["needs_human"], false);

    let (is_err, fetched) = call_tool(
        &client,
        &base,
        "bridge_item_get",
        json!({ "item_id": item_id }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(fetched["item"]["needs_human"], false);

    // Toggle back to true and verify unrelated partial updates preserve needs_human.
    let (is_err, reenabled) = call_tool(
        &client,
        &base,
        "bridge_item_update",
        json!({ "item_id": item_id, "needs_human": true }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(reenabled["needs_human"], true);

    let (is_err, title_only) = call_tool(
        &client,
        &base,
        "bridge_item_update",
        json!({ "item_id": item_id, "title": "Verify hardware sensor calibration (rev 2)" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(title_only["needs_human"], true);
}

async fn seed_live_goal_turns(store: &SqliteStore, goal: &bridge_core::Goal, item_id: &str) {
    let thread_scope = thread_channel(goal.thread_id.as_deref().expect("goal tracking thread"));
    let item_scope = format!("item:{item_id}");
    for (agent, scope, seq, state) in [
        (
            "agent-alpha",
            thread_scope.as_str(),
            101,
            DispatchRunState::Succeeded,
        ),
        (
            "agent-alpha",
            item_scope.as_str(),
            102,
            DispatchRunState::Failed,
        ),
        (
            "agent-beta",
            item_scope.as_str(),
            103,
            DispatchRunState::Succeeded,
        ),
        // Retired runs and unrelated scopes must not be counted.
        (
            "agent-beta",
            thread_scope.as_str(),
            104,
            DispatchRunState::Retired,
        ),
        (
            "agent-gamma",
            "channel:general",
            105,
            DispatchRunState::Succeeded,
        ),
    ] {
        record_dispatch_run(store, "alpha", agent, scope, seq, state).await;
    }
}

#[tokio::test]
async fn goal_get_returns_live_turns_used_today_by_agent_and_steering_focus() {
    let store = sqlite_store_with_project("alpha").await;
    let goal = seed_numeric_goal(&store, "alpha", GoalStatus::Active, "Cut p95 latency").await;

    let admin_state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (admin_addr, _h1) = spawn_mcp_server(
        admin_state,
        Some(make_caller("hub-owner", AgentRole::Admin)),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let admin_base = format!("http://{admin_addr}");

    let (is_err, updated) = call_tool(
        &client,
        &admin_base,
        "bridge_goal_upsert",
        json!({
            "goal_id": goal.id,
            "steering_focus": "Focus on query planner indexes before caching"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "admin steering_focus upsert failed: {updated}");

    let (is_err, item) = call_tool(
        &client,
        &admin_base,
        "bridge_item_create",
        json!({
            "project_slug": "alpha",
            "title": "Add covering index",
            "kind": "task"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let item_id = item["id"].as_str().expect("item id").to_string();

    store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: item_id.clone(),
            checklist_item_id: None,
            created_by: "hub-owner".to_string(),
        })
        .await
        .expect("link item to goal");

    seed_live_goal_turns(&store, &goal, &item_id).await;

    let (is_err, fetched) = call_tool(
        &client,
        &admin_base,
        "bridge_goal_get",
        json!({ "goal_id": goal.id }),
    )
    .await
    .unwrap();
    assert!(!is_err, "bridge_goal_get failed: {fetched}");
    assert_eq!(
        fetched["goal"]["steering_focus"],
        "Focus on query planner indexes before caching"
    );
    assert_eq!(fetched["goal"]["turns_used_today"], 3);
    assert_eq!(
        fetched["goal"]["turns_by_agent"],
        json!({ "agent-alpha": 2, "agent-beta": 1 })
    );

    let (is_err, listed) = call_tool(
        &client,
        &admin_base,
        "bridge_goal_list",
        json!({ "project_slug": "alpha" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "bridge_goal_list failed: {listed}");
    assert_eq!(listed["goals"][0]["turns_used_today"], 3);
    assert_eq!(
        listed["goals"][0]["turns_by_agent"],
        json!({ "agent-alpha": 2, "agent-beta": 1 })
    );
    assert_eq!(
        listed["goals"][0]["steering_focus"],
        "Focus on query planner indexes before caching"
    );
}

#[tokio::test]
async fn goal_upsert_steering_focus_is_admin_only_and_supports_clear() {
    let store = sqlite_store_with_project("alpha").await;
    let draft_goal = seed_numeric_goal(&store, "alpha", GoalStatus::Draft, "Draft goal").await;
    let active_goal = seed_numeric_goal(&store, "alpha", GoalStatus::Active, "Active goal").await;

    let agent_state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (agent_addr, _h1) = spawn_mcp_server(
        agent_state,
        Some(make_caller("agent-alpha", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let admin_state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (admin_addr, _h2) = spawn_mcp_server(
        admin_state,
        Some(make_caller("hub-owner", AgentRole::Admin)),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let agent_base = format!("http://{agent_addr}");
    let admin_base = format!("http://{admin_addr}");

    // Non-admin attempts to set/clear steering_focus are forbidden on draft, active, and create.
    for args in [
        json!({ "goal_id": draft_goal.id, "steering_focus": "Unauthorized focus" }),
        json!({ "goal_id": active_goal.id, "steering_focus": "Unauthorized focus" }),
        json!({ "goal_id": draft_goal.id, "clear_steering_focus": true }),
        json!({
            "project_slug": "alpha",
            "title": "New agent draft",
            "steering_focus": "Unauthorized focus"
        }),
    ] {
        let (is_err, body) = call_tool(&client, &agent_base, "bridge_goal_upsert", args)
            .await
            .unwrap();
        assert!(is_err, "non-admin steering_focus must fail: {body}");
        assert_eq!(body["code"], "forbidden", "{body}");
    }

    // Admin sets steering_focus, rejects oversized input, clears it, and sets on create.
    let (is_err, set_res) = call_tool(
        &client,
        &admin_base,
        "bridge_goal_upsert",
        json!({
            "goal_id": active_goal.id,
            "steering_focus": "  Prioritize core throughput over secondary UI  "
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "admin set steering_focus failed: {set_res}");
    assert_eq!(
        set_res["steering_focus"],
        "Prioritize core throughput over secondary UI"
    );

    let oversized = "x".repeat(MAX_GOAL_STEERING_FOCUS_CHARS + 1);
    let (is_err, bad_len) = call_tool(
        &client,
        &admin_base,
        "bridge_goal_upsert",
        json!({
            "goal_id": active_goal.id,
            "steering_focus": oversized
        }),
    )
    .await
    .unwrap();
    assert!(is_err, "oversized steering_focus must fail");
    assert_eq!(bad_len["code"], "invalid_input", "{bad_len}");

    let (is_err, cleared) = call_tool(
        &client,
        &admin_base,
        "bridge_goal_upsert",
        json!({
            "goal_id": active_goal.id,
            "clear_steering_focus": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "admin clear steering_focus failed: {cleared}");
    assert!(cleared.get("steering_focus").is_none() || cleared["steering_focus"].is_null());

    let (is_err, created_with_focus) = call_tool(
        &client,
        &admin_base,
        "bridge_goal_upsert",
        json!({
            "project_slug": "alpha",
            "title": "Admin created goal with focus",
            "status": "active",
            "steering_focus": "Ship benchmark harness first"
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "admin create with steering_focus failed: {created_with_focus}"
    );
    assert_eq!(
        created_with_focus["steering_focus"],
        "Ship benchmark harness first"
    );
}

#[tokio::test]
async fn goal_step_submit_emits_step_submitted_goal_event_once() {
    let store = sqlite_store_with_project("alpha").await;
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "alpha".to_string(),
            title: "Ship release checklist".to_string(),
            statement: "Complete every verification step cleanly.".to_string(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "chk-1".to_string(),
                text: "Verify release smoke suite".to_string(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(20),
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "hub-owner".to_string(),
        })
        .await
        .expect("create checklist goal");

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("agent-alpha", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let mut rx = store.subscribe();
    let (is_err, first) = call_tool(
        &client,
        &base,
        "bridge_goal_step_submit",
        json!({
            "goal_id": goal.id,
            "checklist_item_id": "chk-1",
            "summary": "All smoke checks passed cleanly."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "step submit failed: {first}");
    let sub_id = first["submission"]["id"].as_str().expect("submission id");
    let approval_id = first["approval_id"].as_str().expect("approval id");

    let mut step_events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let HubEvent::GoalEvent {
            project_slug,
            goal_id,
            event_kind,
            payload,
        } = ev
            && event_kind == "step_submitted"
        {
            step_events.push((project_slug, goal_id, payload));
        }
    }
    assert_eq!(step_events.len(), 1);
    assert_eq!(step_events[0].0, "alpha");
    assert_eq!(step_events[0].1, goal.id);
    assert_eq!(step_events[0].2["submission_id"], sub_id);
    assert_eq!(step_events[0].2["checklist_item_id"], "chk-1");
    assert_eq!(step_events[0].2["submitted_by"], "agent-alpha");
    assert_eq!(step_events[0].2["approval_id"], approval_id);

    // Deduplicated re-submission must not emit a duplicate GoalEvent.
    let (is_err, second) = call_tool(
        &client,
        &base,
        "bridge_goal_step_submit",
        json!({
            "goal_id": goal.id,
            "checklist_item_id": "chk-1",
            "summary": "Re-submitting pending step."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "dedup step submit failed: {second}");
    let mut dup_events = 0usize;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, HubEvent::GoalEvent { ref event_kind, .. } if event_kind == "step_submitted")
        {
            dup_events += 1;
        }
    }
    assert_eq!(dup_events, 0);
}
