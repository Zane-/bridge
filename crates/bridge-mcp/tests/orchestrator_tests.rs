//! Integration tests for all 12 Orchestrator MCP tools, `BridgeHooks` extensions, provenance
//! security gates, subagent fan-out caps, live wait wakeups, and `OwnerOnly` isolation.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bridge_core::access::{MemberAccess, ProjectFrom};
use bridge_core::{
    ActiveBuildLease, AgentRole, BridgeError, BridgeResult, BridgeStore, BuildLeaseSnapshot,
    BuildPriority, DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER,
    DispatchRun, DispatchRunFilter, DispatchRunState, HostLoadMetrics, HubEvent,
    MAX_ACTIVE_SUBAGENTS_PER_PARENT, MemberRole, MessageSource, ORCH_STEER_EXTERNAL_REF_PREFIX,
    PermissionProfile, PostMessage, ReadMessagesFilter, ReviewRecord, RunEvent, RunEventData,
    SYSTEM_AUTHOR_ID, SessionRoute, SessionState, SubagentStatus, UpdateSubagentTask,
    UpsertProject, WorkItem, now_rfc3339, subagent_channel,
};
use bridge_mcp::{
    BridgeHooks, CallScope, McpCaller, McpState, MemberScope, ProjectReach, authorize_member, reach,
};
use common::{MockStore, call_tool, make_caller, spawn_mcp_server};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};

struct OrchestratorTestHooks {
    active_leases: Mutex<Vec<ActiveBuildLease>>,
    allowed_targets: BTreeSet<String>,
}

impl OrchestratorTestHooks {
    fn new(allowed_targets: &[&str], active_leases: Vec<ActiveBuildLease>) -> Self {
        Self {
            active_leases: Mutex::new(active_leases),
            allowed_targets: allowed_targets
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
        }
    }

    fn snapshot_from_leases(leases: &[ActiveBuildLease]) -> BuildLeaseSnapshot {
        let used_units: usize = leases.iter().map(|l| l.units).sum();
        let pool_capacity = 8;
        BuildLeaseSnapshot {
            pool_capacity,
            used_units,
            available_units: pool_capacity.saturating_sub(used_units),
            host: HostLoadMetrics {
                cpu_count: 12,
                load_1m: 1.5,
                load_5m: 1.2,
                load_15m: 1.0,
                load_high_watermark: 15.0,
                load_shedding: false,
            },
            active: leases.to_vec(),
            queued: Vec::new(),
            updated_at: now_rfc3339(),
        }
    }
}

#[async_trait]
impl BridgeHooks for OrchestratorTestHooks {
    async fn sync_github(
        &self,
        project: &str,
        _pr_numbers: Option<Vec<u64>>,
    ) -> BridgeResult<Value> {
        Ok(json!({ "synced": false, "project": project }))
    }

    async fn post_github_review(
        &self,
        _item: &WorkItem,
        _review: &ReviewRecord,
    ) -> BridgeResult<Option<String>> {
        Ok(None)
    }

    async fn build_leases_snapshot(&self) -> BridgeResult<BuildLeaseSnapshot> {
        let leases = self
            .active_leases
            .lock()
            .map_err(|e| BridgeError::Storage(e.to_string()))?;
        Ok(Self::snapshot_from_leases(&leases))
    }

    async fn release_build_lease(
        &self,
        lease_id: &str,
    ) -> BridgeResult<(bool, BuildLeaseSnapshot)> {
        let mut leases = self
            .active_leases
            .lock()
            .map_err(|e| BridgeError::Storage(e.to_string()))?;
        let before = leases.len();
        leases.retain(|l| l.id != lease_id);
        let released = leases.len() < before;
        Ok((released, Self::snapshot_from_leases(&leases)))
    }

    async fn validate_subagent_target(
        &self,
        project_slug: &str,
        target_agent_id: &str,
    ) -> BridgeResult<()> {
        if self
            .allowed_targets
            .contains(&target_agent_id.to_ascii_lowercase())
        {
            Ok(())
        } else {
            Err(BridgeError::InvalidInput(format!(
                "agent '{target_agent_id}' is not enabled for project '{project_slug}'"
            )))
        }
    }
}

struct RunFixture<'a> {
    id: &'a str,
    project: &'a str,
    agent: &'a str,
    scope: &'a str,
    state: DispatchRunState,
    source: MessageSource,
    author_role: Option<AgentRole>,
}

fn sample_lease(id: &str, project_slug: &str) -> ActiveBuildLease {
    let now = now_rfc3339();
    ActiveBuildLease {
        id: id.to_string(),
        project_slug: project_slug.to_string(),
        holder: "worker-a".to_string(),
        label: "cargo test".to_string(),
        units: 4,
        priority: BuildPriority::Normal,
        nice_level: 10,
        pid: Some(4242),
        acquired_at: now.clone(),
        heartbeat_at: now.clone(),
        expires_at: now,
    }
}

fn build_run(spec: &RunFixture<'_>) -> DispatchRun {
    DispatchRun {
        id: spec.id.to_string(),
        route_id: format!("route-{}", spec.id),
        agent_id: spec.agent.to_string(),
        project_slug: spec.project.to_string(),
        scope_key: spec.scope.to_string(),
        trigger_seq: 1,
        trigger_source: spec.source,
        trigger_author_id: "operator".to_string(),
        trigger_author_role: spec.author_role,
        origin: None,
        state: spec.state,
        worker_id: "worker-1".to_string(),
        summary: None,
        error: None,
        started_at: now_rfc3339(),
        finished_at: spec.state.is_terminal().then(now_rfc3339),
        reply_channel: spec.scope.to_string(),
        worktree_branch: Some(format!("bridge/{}/slice", spec.agent)),
        permission_profile: PermissionProfile::WorktreeEdit,
        runtime: "mock".to_string(),
        streams_events: true,
        reply_message_seq: None,
        input_tokens: None,
        output_tokens: None,
        cache_read_tokens: None,
        cost_usd: None,
        duration_ms: None,
        event_count: 0,
        last_event_at: None,
        cancel_requested_at: None,
        cancel_requested_by: None,
    }
}

fn sample_session_route(id: &str, project_slug: &str, agent_id: &str) -> SessionRoute {
    let now = now_rfc3339();
    SessionRoute {
        id: id.to_string(),
        agent_id: agent_id.to_string(),
        project_slug: project_slug.to_string(),
        scope_key: "thread:thr-1".to_string(),
        reply_channel: "thread:thr-1".to_string(),
        runtime: "mock".to_string(),
        session_id: "sess-1".to_string(),
        cwd: "/tmp/repo".to_string(),
        worktree_branch: None,
        state: SessionState::Idle,
        permission_profile: PermissionProfile::WorktreeEdit,
        turn_count: 3,
        consecutive_agent_turns: 0,
        last_dispatched_seq: 10,
        last_error: None,
        created_at: now.clone(),
        updated_at: now,
        reset_at: None,
    }
}

async fn seed_project(store: &MockStore, slug: &str) -> BridgeResult<()> {
    let _ = store
        .upsert_project(UpsertProject {
            slug: slug.to_string(),
            name: slug.to_uppercase(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    Ok(())
}

fn dispatched_client(profile: &str, run_id: Option<&str>) -> BridgeResult<reqwest::Client> {
    let mut headers = HeaderMap::new();
    headers.insert(DISPATCHED_SESSION_HEADER, HeaderValue::from_static("1"));
    headers.insert(
        DISPATCHED_PROFILE_HEADER,
        HeaderValue::from_str(profile).map_err(|e| BridgeError::InvalidInput(e.to_string()))?,
    );
    if let Some(rid) = run_id {
        headers.insert(
            DISPATCHED_RUN_HEADER,
            HeaderValue::from_str(rid).map_err(|e| BridgeError::InvalidInput(e.to_string()))?,
        );
    }
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .map_err(|e| BridgeError::Connector(e.to_string()))
}

async fn seed_observability_fixtures(store: &MockStore) -> BridgeResult<()> {
    seed_project(store, "alpha").await?;
    seed_project(store, "beta").await?;
    for spec in [
        RunFixture {
            id: "drun-active",
            project: "alpha",
            agent: "worker-a",
            scope: "item:item-1",
            state: DispatchRunState::Running,
            source: MessageSource::Web,
            author_role: Some(AgentRole::Admin),
        },
        RunFixture {
            id: "drun-done",
            project: "beta",
            agent: "worker-b",
            scope: "thread:thr-2",
            state: DispatchRunState::Succeeded,
            source: MessageSource::Mcp,
            author_role: Some(AgentRole::Admin),
        },
    ] {
        store.seed_run(build_run(&spec))?;
    }
    let events: Vec<RunEvent> = (1..=50)
        .map(|seq| RunEvent {
            run_id: "drun-active".to_string(),
            seq,
            ts: now_rfc3339(),
            data: RunEventData::Text {
                text: format!("step {seq}"),
            },
        })
        .collect();
    store.seed_run_events("drun-active", events)?;
    store.seed_session_route(sample_session_route("route-1", "alpha", "worker-a"))?;
    store.seed_session_route(sample_session_route("route-2", "beta", "worker-b"))?;
    Ok(())
}

#[tokio::test]
async fn observability_tools_list_runs_inspect_tail_events_and_sessions() {
    let store = Arc::new(MockStore::new());
    seed_observability_fixtures(&store).await.unwrap();

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");
    let client = dispatched_client("read_review_reply", None).unwrap();

    let (is_err, active_runs) = call_tool(
        &client,
        &base,
        "bridge_runs_list",
        json!({ "project_slug": "alpha", "active_only": true }),
    )
    .await
    .unwrap();
    assert!(!is_err && active_runs["runs"].as_array().unwrap().len() == 1);
    assert_eq!(active_runs["runs"][0]["id"], "drun-active");

    let (is_err, bad_state) = call_tool(
        &client,
        &base,
        "bridge_runs_list",
        json!({ "state": "not_a_state" }),
    )
    .await
    .unwrap();
    assert!(is_err && bad_state["code"] == "invalid_input");

    let (is_err, inspected) = call_tool(
        &client,
        &base,
        "bridge_run_inspect",
        json!({ "run_id": "drun-active", "tail_events": 10 }),
    )
    .await
    .unwrap();
    assert!(!is_err && inspected["total_events"] == 50 && inspected["has_more"] == true);
    let tail = inspected["events"].as_array().unwrap();
    assert_eq!(
        (tail.len(), tail[0]["seq"].as_i64(), tail[9]["seq"].as_i64()),
        (10, Some(41), Some(50))
    );

    let (is_err, full_tail) = call_tool(
        &client,
        &base,
        "bridge_run_inspect",
        json!({ "run_id": "drun-active", "tail_events": 50 }),
    )
    .await
    .unwrap();
    assert!(
        !is_err
            && full_tail["has_more"] == false
            && full_tail["events"].as_array().unwrap().len() == 50
    );

    let (is_err, sessions) = call_tool(
        &client,
        &base,
        "bridge_sessions_list",
        json!({ "project_slug": "alpha", "limit": 10 }),
    )
    .await
    .unwrap();
    assert!(!is_err && sessions["sessions"].as_array().unwrap().len() == 1);
    assert_eq!(sessions["sessions"][0]["agent_id"], "worker-a");
}

#[tokio::test]
async fn leases_status_and_read_review_reply_profile_enforcement() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let hooks = Arc::new(OrchestratorTestHooks::new(
        &["worker-a"],
        vec![sample_lease("lease-1", "alpha")],
    ));
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        hooks,
    ));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");
    let client = dispatched_client("read_review_reply", None).unwrap();

    let (is_err, leases) = call_tool(&client, &base, "bridge_leases_status", json!({}))
        .await
        .unwrap();
    assert!(!is_err, "{leases}");
    assert_eq!(leases["used_units"], 4);
    assert_eq!(leases["active"][0]["id"], "lease-1");

    let (is_err, subs) = call_tool(&client, &base, "bridge_subagent_status", json!({}))
        .await
        .unwrap();
    assert!(!is_err, "{subs}");
    assert_eq!(subs["count"], 0);

    for (tool, args) in [
        ("bridge_run_cancel", json!({ "run_id": "drun-1" })),
        (
            "bridge_run_steer",
            json!({ "run_id": "drun-1", "text": "focus" }),
        ),
        ("bridge_lease_cancel", json!({ "lease_id": "lease-1" })),
        ("bridge_dispatch_pause", json!({ "paused": true })),
        (
            "bridge_subagent_spawn",
            json!({ "project_slug": "alpha", "target_agent_id": "worker-a", "prompt": "check" }),
        ),
        ("bridge_subagent_wait", json!({ "subagent_ids": ["sub-1"] })),
        ("bridge_subagent_cancel", json!({ "subagent_id": "sub-1" })),
    ] {
        let (is_err, payload) = call_tool(&client, &base, tool, args).await.unwrap();
        assert!(is_err, "{tool} must be forbidden in ReadReviewReply");
        assert_eq!(payload["code"], "forbidden", "{tool}: {payload}");
    }
}

#[tokio::test]
async fn noop_hooks_report_unattached_build_lease_pool() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    for (tool, args) in [
        ("bridge_leases_status", json!({})),
        ("bridge_lease_cancel", json!({ "lease_id": "lease-1" })),
    ] {
        let (is_err, payload) = call_tool(&client, &base, tool, args).await.unwrap();
        assert!(is_err, "{tool} should error on NoopBridgeHooks");
        assert_eq!(payload["code"], "invalid_input");
    }
}

#[tokio::test]
async fn run_cancel_handles_self_guard_quiet_audit_and_subagent_channel() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    for spec in [
        RunFixture {
            id: "drun-parent",
            project: "alpha",
            agent: "lead-agent",
            scope: "thread:thr-1",
            state: DispatchRunState::Running,
            source: MessageSource::Web,
            author_role: Some(AgentRole::Admin),
        },
        RunFixture {
            id: "drun-peer",
            project: "alpha",
            agent: "worker-a",
            scope: "item:item-2",
            state: DispatchRunState::Running,
            source: MessageSource::Web,
            author_role: Some(AgentRole::Admin),
        },
        RunFixture {
            id: "drun-sub",
            project: "alpha",
            agent: "worker-b",
            scope: "subagent:sub-1234",
            state: DispatchRunState::Running,
            source: MessageSource::System,
            author_role: Some(AgentRole::Agent),
        },
    ] {
        store.seed_run(build_run(&spec)).unwrap();
    }

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");
    let client = dispatched_client("worktree_edit", Some("drun-parent")).unwrap();

    let (is_err, err_self) = call_tool(
        &client,
        &base,
        "bridge_run_cancel",
        json!({ "run_id": "drun-parent" }),
    )
    .await
    .unwrap();
    assert!(is_err && err_self["code"] == "invalid_input");

    let (is_err, cancelled) = call_tool(
        &client,
        &base,
        "bridge_run_cancel",
        json!({ "run_id": "drun-peer", "reason": "superseded by @worker-b" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "{cancelled}");
    assert_eq!(cancelled["run"]["cancel_requested_by"], "lead-agent");
    let peer_msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some("item:item-2".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(peer_msgs.len(), 1);
    assert_eq!(peer_msgs[0].mentions, Vec::<String>::new());
    assert!(peer_msgs[0].quiet);

    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_run_cancel",
        json!({ "run_id": "drun-sub", "reason": "stopping child" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let sub_msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some("subagent:sub-1234".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(sub_msgs.len(), 0);

    let (is_err, self_cancelled) = call_tool(
        &client,
        &base,
        "bridge_run_cancel",
        json!({ "run_id": "drun-parent", "allow_self": true }),
    )
    .await
    .unwrap();
    assert!(!is_err, "{self_cancelled}");
    assert_eq!(self_cancelled["run"]["cancel_requested_by"], "lead-agent");
}

#[tokio::test]
async fn run_steer_rejects_self_and_posts_orch_steer_system_message() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    for spec in [
        RunFixture {
            id: "drun-parent",
            project: "alpha",
            agent: "lead-agent",
            scope: "thread:thr-1",
            state: DispatchRunState::Running,
            source: MessageSource::Web,
            author_role: Some(AgentRole::Admin),
        },
        RunFixture {
            id: "drun-active",
            project: "alpha",
            agent: "worker-a",
            scope: "item:item-2",
            state: DispatchRunState::Running,
            source: MessageSource::Web,
            author_role: Some(AgentRole::Admin),
        },
        RunFixture {
            id: "drun-finished",
            project: "alpha",
            agent: "worker-a",
            scope: "item:item-3",
            state: DispatchRunState::Succeeded,
            source: MessageSource::Web,
            author_role: Some(AgentRole::Admin),
        },
    ] {
        store.seed_run(build_run(&spec)).unwrap();
    }

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");
    let client = dispatched_client("worktree_edit", Some("drun-parent")).unwrap();

    let (is_err, self_steer) = call_tool(
        &client,
        &base,
        "bridge_run_steer",
        json!({ "run_id": "drun-parent", "text": "steer myself" }),
    )
    .await
    .unwrap();
    assert!(is_err && self_steer["code"] == "invalid_input");

    let (is_err, err_term) = call_tool(
        &client,
        &base,
        "bridge_run_steer",
        json!({ "run_id": "drun-finished", "text": "stop now", "mode": "interrupt" }),
    )
    .await
    .unwrap();
    assert!(is_err && err_term["code"] == "conflict");

    let (is_err, interrupted) = call_tool(
        &client,
        &base,
        "bridge_run_steer",
        json!({ "run_id": "drun-active", "text": "pivot now", "mode": "interrupt" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "{interrupted}");
    assert_eq!(interrupted["run"]["cancel_requested_by"], "lead-agent");
    assert_eq!(interrupted["message"]["author_id"], SYSTEM_AUTHOR_ID);
    assert_eq!(
        interrupted["message"]["author_display"],
        "lead-agent (steer)"
    );
    assert_eq!(interrupted["message"]["author_role"], "agent");
    assert_eq!(interrupted["message"]["source"], "system");
    assert!(
        interrupted["message"]["external_ref"]
            .as_str()
            .is_some_and(|r| r.starts_with(ORCH_STEER_EXTERNAL_REF_PREFIX)),
        "expected orch-steer: prefix, got {}",
        interrupted["message"]["external_ref"]
    );
    assert_eq!(
        interrupted["message"]["body"],
        "@worker-a [steer by lead-agent] pivot now"
    );
}

#[tokio::test]
async fn lease_cancel_and_dispatch_pause_toggle_hub_controls() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    store
        .seed_run(build_run(&RunFixture {
            id: "drun-parent",
            project: "alpha",
            agent: "lead-agent",
            scope: "thread:thr-1",
            state: DispatchRunState::Running,
            source: MessageSource::Web,
            author_role: Some(AgentRole::Admin),
        }))
        .unwrap();

    let hooks = Arc::new(OrchestratorTestHooks::new(
        &["worker-a"],
        vec![sample_lease("lease-1", "alpha")],
    ));
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        hooks,
    ));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");
    let client = dispatched_client("worktree_edit", Some("drun-parent")).unwrap();

    let (is_err, lease_res) = call_tool(
        &client,
        &base,
        "bridge_lease_cancel",
        json!({ "lease_id": "lease-1", "reason": "stale build" }),
    )
    .await
    .unwrap();
    assert!(!is_err && lease_res["released"] == true && lease_res["snapshot"]["used_units"] == 0);

    let (is_err, paused) = call_tool(
        &client,
        &base,
        "bridge_dispatch_pause",
        json!({ "paused": true, "reason": "maintenance" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "{paused}");
    assert_eq!(paused["control"]["paused"], true);
    assert_eq!(paused["control"]["updated_by"], "lead-agent");
    assert_eq!(paused["reason"], "maintenance");
}

#[tokio::test]
async fn subagent_spawn_validates_kickoffs_and_enforces_fanout_cap() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let hooks = Arc::new(OrchestratorTestHooks::new(
        &["worker-a", "worker-b"],
        Vec::new(),
    ));
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        hooks,
    ));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    for args in [
        json!({ "project_slug": "alpha", "target_agent_id": "unknown-bot", "prompt": "hi" }),
        json!({ "project_slug": "alpha", "target_agent_id": "worker-a", "prompt": "hi", "effort": "turbo" }),
        json!({ "project_slug": "alpha", "target_agent_id": "worker-a", "prompt": "hi", "model_override": "--evil" }),
    ] {
        let (is_err, res) = call_tool(&client, &base, "bridge_subagent_spawn", args)
            .await
            .unwrap();
        assert!(is_err && res["code"] == "invalid_input", "{res}");
    }

    let mut ids = Vec::new();
    for i in 0..MAX_ACTIVE_SUBAGENTS_PER_PARENT {
        let mode = if i % 2 == 0 { "isolated" } else { "read_only" };
        let (is_err, res) = call_tool(
            &client,
            &base,
            "bridge_subagent_spawn",
            json!({
                "project_slug": "alpha",
                "target_agent_id": "worker-a",
                "prompt": format!("Slice #{i}"),
                "role": "builder",
                "worktree_mode": mode,
                "effort": "high"
            }),
        )
        .await
        .unwrap();
        assert!(!is_err, "spawn #{i} failed: {res}");
        let sub_id = res["subagent"]["id"].as_str().unwrap().to_string();
        assert_eq!(res["subagent"]["depth"], 1);
        assert_eq!(res["subagent"]["channel"], subagent_channel(&sub_id));
        ids.push(sub_id);
    }

    let work_msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(subagent_channel(&ids[0])),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(work_msgs.len(), 1);
    assert_eq!(work_msgs[0].author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(work_msgs[0].author_role, Some(AgentRole::Agent));
    assert_eq!(work_msgs[0].source, MessageSource::System);
    assert_eq!(work_msgs[0].mentions, vec!["worker-a".to_string()]);
    assert_eq!(
        work_msgs[0].external_ref.as_deref(),
        Some(format!("subagent-work:{}", ids[0]).as_str())
    );

    let read_msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(subagent_channel(&ids[1])),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        read_msgs[0].external_ref.as_deref(),
        Some(format!("subagent-read:{}", ids[1]).as_str())
    );

    let (is_err, capped) = call_tool(
        &client,
        &base,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "worker-b", "prompt": "overflow" }),
    )
    .await
    .unwrap();
    assert!(is_err && capped["code"] == "conflict", "{capped}");
}

#[tokio::test]
async fn subagent_wait_wakes_immediately_on_subagent_updated_event() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let (_, s1) = call_tool(
        &client,
        &base,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "worker-a", "prompt": "Slice 1" }),
    )
    .await
    .unwrap();
    let (_, s2) = call_tool(
        &client,
        &base,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "worker-b", "prompt": "Slice 2" }),
    )
    .await
    .unwrap();
    let id1 = s1["subagent"]["id"].as_str().unwrap().to_string();
    let id2 = s2["subagent"]["id"].as_str().unwrap().to_string();

    let store_bg = Arc::clone(&store);
    let finish_id = id1.clone();
    let updater = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = store_bg
            .post_message(PostMessage {
                project_slug: "alpha".to_string(),
                channel: subagent_channel(&finish_id),
                author_id: "worker-a".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "All checks passed on slice 1.".to_string(),
                mentions: Vec::new(),
                source: MessageSource::Dispatched,
                external_ref: None,
            })
            .await;
        let _ = store_bg
            .update_subagent(
                &finish_id,
                UpdateSubagentTask {
                    status: Some(SubagentStatus::Completed),
                    result_summary: Some(Some("ok".to_string())),
                    ..UpdateSubagentTask::default()
                },
            )
            .await;
    });

    let (is_err, waited) = call_tool(
        &client,
        &base,
        "bridge_subagent_wait",
        json!({ "subagent_ids": [&id1, &id2], "wait_all": false, "timeout_secs": 10 }),
    )
    .await
    .unwrap();
    updater.await.unwrap();
    assert!(!is_err, "{waited}");
    assert_eq!(waited["ready"], true);
    assert_eq!(waited["timed_out"], false);
    assert_eq!(waited["subagents"][0]["status"], "completed");
    assert_eq!(
        waited["subagents"][0]["latest_reply"]["body"],
        "All checks passed on slice 1."
    );
}

#[tokio::test]
async fn subagent_status_detail_and_cancel_linked_child_run() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let (_, s1) = call_tool(
        &client,
        &base,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "worker-a", "prompt": "Done" }),
    )
    .await
    .unwrap();
    let (_, s2) = call_tool(
        &client,
        &base,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "worker-b", "prompt": "Active" }),
    )
    .await
    .unwrap();
    let id1 = s1["subagent"]["id"].as_str().unwrap().to_string();
    let id2 = s2["subagent"]["id"].as_str().unwrap().to_string();

    store
        .update_subagent(
            &id1,
            UpdateSubagentTask {
                status: Some(SubagentStatus::Completed),
                ..UpdateSubagentTask::default()
            },
        )
        .await
        .unwrap();
    store
        .seed_run(build_run(&RunFixture {
            id: "drun-child-2",
            project: "alpha",
            agent: "worker-b",
            scope: &subagent_channel(&id2),
            state: DispatchRunState::Running,
            source: MessageSource::System,
            author_role: Some(AgentRole::Agent),
        }))
        .unwrap();
    store
        .update_subagent(
            &id2,
            UpdateSubagentTask {
                status: Some(SubagentStatus::Running),
                child_run_id: Some(Some("drun-child-2".to_string())),
                ..UpdateSubagentTask::default()
            },
        )
        .await
        .unwrap();

    let (is_err, detail) = call_tool(
        &client,
        &base,
        "bridge_subagent_status",
        json!({ "subagent_id": &id2, "include_messages": false }),
    )
    .await
    .unwrap();
    assert!(!is_err, "{detail}");
    assert_eq!(detail["child_run"]["id"], "drun-child-2");
    assert!(detail.get("messages").is_none());

    let (is_err, cancelled) = call_tool(
        &client,
        &base,
        "bridge_subagent_cancel",
        json!({ "subagent_id": &id2, "reason": "no longer needed" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "{cancelled}");
    assert_eq!(cancelled["subagent"]["status"], "cancelled");
    assert_eq!(cancelled["subagent"]["error"], "no longer needed");
    let child_run = store
        .get_dispatch_run("drun-child-2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child_run.cancel_requested_by.as_deref(), Some("lead-agent"));

    // Already-completed subagent is never overwritten by cancel.
    let (is_err, unchanged) = call_tool(
        &client,
        &base,
        "bridge_subagent_cancel",
        json!({ "subagent_id": &id1, "reason": "too late" }),
    )
    .await
    .unwrap();
    assert!(!is_err && unchanged["subagent"]["status"] == "completed");
}

#[tokio::test]
async fn subagent_wait_supports_wait_all_and_timeout() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let (_, s1) = call_tool(
        &client,
        &base,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "worker-a", "prompt": "A" }),
    )
    .await
    .unwrap();
    let (_, s2) = call_tool(
        &client,
        &base,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "worker-b", "prompt": "B" }),
    )
    .await
    .unwrap();
    let id1 = s1["subagent"]["id"].as_str().unwrap().to_string();
    let id2 = s2["subagent"]["id"].as_str().unwrap().to_string();

    let store_bg = Arc::clone(&store);
    let (a, b) = (id1.clone(), id2.clone());
    let updater = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let _ = store_bg
            .update_subagent(
                &a,
                UpdateSubagentTask {
                    status: Some(SubagentStatus::Completed),
                    ..UpdateSubagentTask::default()
                },
            )
            .await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        let _ = store_bg
            .update_subagent(
                &b,
                UpdateSubagentTask {
                    status: Some(SubagentStatus::Failed),
                    error: Some(Some("build failed".to_string())),
                    ..UpdateSubagentTask::default()
                },
            )
            .await;
    });

    let (is_err, waited) = call_tool(
        &client,
        &base,
        "bridge_subagent_wait",
        json!({ "subagent_ids": [&id1, &id2], "wait_all": true, "timeout_secs": 10 }),
    )
    .await
    .unwrap();
    updater.await.unwrap();
    assert!(!is_err, "{waited}");
    assert_eq!(waited["ready"], true);
    assert_eq!(waited["timed_out"], false);
    assert_eq!(waited["subagents"][0]["status"], "completed");
    assert_eq!(waited["subagents"][1]["status"], "failed");

    let (_, s3) = call_tool(
        &client,
        &base,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "worker-a", "prompt": "Slow" }),
    )
    .await
    .unwrap();
    let id3 = s3["subagent"]["id"].as_str().unwrap().to_string();

    let (is_err, timed_out) = call_tool(
        &client,
        &base,
        "bridge_subagent_wait",
        json!({ "subagent_ids": [&id3], "timeout_secs": 1 }),
    )
    .await
    .unwrap();
    assert!(!is_err, "{timed_out}");
    assert_eq!(timed_out["ready"], false);
    assert_eq!(timed_out["timed_out"], true);
}

fn provenance_cases() -> Vec<(RunFixture<'static>, bool)> {
    vec![
        (
            RunFixture {
                id: "drun-human-web",
                project: "alpha",
                agent: "lead-agent",
                scope: "thread:thr-1",
                state: DispatchRunState::Running,
                source: MessageSource::Web,
                author_role: Some(AgentRole::Admin),
            },
            true,
        ),
        (
            RunFixture {
                id: "drun-human-mcp",
                project: "alpha",
                agent: "lead-agent",
                scope: "item:item-1",
                state: DispatchRunState::Running,
                source: MessageSource::Mcp,
                author_role: Some(AgentRole::Admin),
            },
            true,
        ),
        (
            RunFixture {
                id: "drun-depth1",
                project: "alpha",
                agent: "lead-agent",
                scope: "subagent:sub-abcd1234",
                state: DispatchRunState::Running,
                source: MessageSource::Web,
                author_role: Some(AgentRole::Admin),
            },
            false,
        ),
        (
            RunFixture {
                id: "drun-peer",
                project: "alpha",
                agent: "lead-agent",
                scope: "thread:thr-1",
                state: DispatchRunState::Running,
                source: MessageSource::Dispatched,
                author_role: Some(AgentRole::Agent),
            },
            false,
        ),
        (
            RunFixture {
                id: "drun-discord",
                project: "alpha",
                agent: "lead-agent",
                scope: "channel:general",
                state: DispatchRunState::Running,
                source: MessageSource::Discord,
                author_role: Some(AgentRole::Admin),
            },
            false,
        ),
        (
            RunFixture {
                id: "drun-github",
                project: "alpha",
                agent: "lead-agent",
                scope: "pr:12",
                state: DispatchRunState::Running,
                source: MessageSource::GitHub,
                author_role: Some(AgentRole::Admin),
            },
            false,
        ),
        (
            RunFixture {
                id: "drun-other-agent",
                project: "alpha",
                agent: "worker-a",
                scope: "thread:thr-1",
                state: DispatchRunState::Running,
                source: MessageSource::Web,
                author_role: Some(AgentRole::Admin),
            },
            false,
        ),
    ]
}

#[tokio::test]
async fn provenance_gate_blocks_peer_discord_subagent_depth_and_spoofed_runs() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let cases = provenance_cases();
    for (spec, _) in &cases {
        store.seed_run(build_run(spec)).unwrap();
    }

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("lead-agent", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");

    for missing in [None, Some("drun-does-not-exist")] {
        let client = dispatched_client("worktree_edit", missing).unwrap();
        let (is_err, payload) = call_tool(
            &client,
            &base,
            "bridge_dispatch_pause",
            json!({ "paused": true }),
        )
        .await
        .unwrap();
        assert!(is_err && payload["code"] == "forbidden", "{missing:?}");
    }

    for (spec, allowed) in &cases {
        let client = dispatched_client("worktree_edit", Some(spec.id)).unwrap();
        let (is_err, payload) = call_tool(
            &client,
            &base,
            "bridge_subagent_spawn",
            json!({ "project_slug": "alpha", "target_agent_id": "worker-a", "prompt": "work" }),
        )
        .await
        .unwrap();
        if *allowed {
            assert!(!is_err, "{} should pass: {payload}", spec.id);
        } else {
            assert!(
                is_err && payload["code"] == "forbidden",
                "{}: {payload}",
                spec.id
            );
        }
    }
}

#[tokio::test]
async fn member_call_and_readonly_isolation_on_orchestrator_tools() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));

    let member_scope = MemberScope {
        member_id: "mem-1".to_string(),
        display_name: "External Contributor".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Contributor)]),
    };
    let member_caller = make_caller("member-bot", AgentRole::Agent).with_member(member_scope);
    let call_caller = McpCaller::call_session(
        "voice-agent",
        CallScope {
            call_id: "call-1".to_string(),
            project_slug: "alpha".to_string(),
            may_act: true,
        },
    );

    let all_12 = [
        ("bridge_runs_list", json!({ "project_slug": "alpha" })),
        ("bridge_run_inspect", json!({ "run_id": "drun-1" })),
        ("bridge_sessions_list", json!({ "project_slug": "alpha" })),
        ("bridge_leases_status", json!({})),
        ("bridge_subagent_status", json!({ "project_slug": "alpha" })),
        ("bridge_run_cancel", json!({ "run_id": "drun-1" })),
        (
            "bridge_run_steer",
            json!({ "run_id": "drun-1", "text": "hi" }),
        ),
        ("bridge_lease_cancel", json!({ "lease_id": "lease-1" })),
        ("bridge_dispatch_pause", json!({ "paused": true })),
        (
            "bridge_subagent_spawn",
            json!({ "project_slug": "alpha", "target_agent_id": "worker-a", "prompt": "hi" }),
        ),
        ("bridge_subagent_wait", json!({ "subagent_ids": ["sub-1"] })),
        ("bridge_subagent_cancel", json!({ "subagent_id": "sub-1" })),
    ];

    for (label, caller) in [("member", member_caller), ("call", call_caller)] {
        let (addr, _handle) = spawn_mcp_server(Arc::clone(&state), Some(caller))
            .await
            .unwrap();
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();
        for (tool, args) in &all_12 {
            let (is_err, payload) = call_tool(&client, &base, tool, args.clone()).await.unwrap();
            assert!(is_err && payload["code"] == "forbidden", "{label} {tool}");
        }
    }

    // ReadOnly owner caller can read runs/subagents but is rejected on all 6 mutating control tools.
    let (addr, _handle) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("observer", AgentRole::ReadOnly)),
    )
    .await
    .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let (is_err, runs) = call_tool(&client, &base, "bridge_runs_list", json!({}))
        .await
        .unwrap();
    assert!(!is_err, "{runs}");
    for (tool, args) in &all_12[5..] {
        if *tool == "bridge_subagent_wait" {
            continue;
        }
        let (is_err, payload) = call_tool(&client, &base, tool, args.clone()).await.unwrap();
        assert!(is_err && payload["code"] == "forbidden", "readonly {tool}");
    }
}

#[tokio::test]
async fn bridge_post_rejects_reserved_subagent_external_ref_prefixes() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("worker-a", AgentRole::Agent)))
        .await
        .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    for ext_ref in [
        "subagent-work:sub-1234",
        "subagent-read:sub-1234",
        "orch-steer:drun-1:abc",
    ] {
        let (is_err, payload) = call_tool(
            &client,
            &base,
            "bridge_post",
            json!({
                "project_slug": "alpha",
                "channel": "subagent:sub-1234",
                "body": "spoof",
                "external_ref": ext_ref
            }),
        )
        .await
        .unwrap();
        assert!(is_err && payload["code"] == "invalid_input", "{ext_ref}");
    }
}

#[tokio::test]
async fn held_turn_is_rejected_on_all_observability_and_wait_tools() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let mut held_caller = make_caller("lead-agent", AgentRole::Agent);
    held_caller.held_to = Some(Arc::new(BTreeSet::from(["alpha".to_string()])));

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(held_caller)).await.unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    for (tool, args) in [
        ("bridge_runs_list", json!({ "project_slug": "alpha" })),
        ("bridge_run_inspect", json!({ "run_id": "drun-1" })),
        ("bridge_sessions_list", json!({ "project_slug": "alpha" })),
        ("bridge_leases_status", json!({})),
        ("bridge_subagent_status", json!({ "project_slug": "alpha" })),
        (
            "bridge_subagent_wait",
            json!({ "subagent_ids": ["sub-1"], "project_slug": "alpha" }),
        ),
        ("bridge_subagent_wait", json!({ "subagent_ids": ["sub-1"] })),
    ] {
        let (is_err, payload) = call_tool(&client, &base, tool, args).await.unwrap();
        assert!(is_err, "held turn must be blocked on {tool}: {payload}");
        assert_eq!(payload["code"], "forbidden", "{tool}: {payload}");
    }
}

async fn seed_member_isolation_fixtures(
    store: &MockStore,
) -> BridgeResult<(bridge_core::Message, bridge_core::Message, DispatchRun)> {
    let public_msg = store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "general".to_string(),
            author_id: "operator".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "Public hello".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let secret_sub_msg = store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "subagent:sub-secret".to_string(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "Private owner subagent prompt".to_string(),
            mentions: vec!["worker-a".to_string()],
            source: MessageSource::System,
            external_ref: Some("subagent-work:sub-secret".to_string()),
        })
        .await?;
    let sub_run = build_run(&RunFixture {
        id: "drun-sub-secret",
        project: "alpha",
        agent: "worker-a",
        scope: "subagent:sub-secret",
        state: DispatchRunState::Running,
        source: MessageSource::System,
        author_role: Some(AgentRole::Agent),
    });
    store.seed_run(sub_run.clone())?;
    Ok((public_msg, secret_sub_msg, sub_run))
}

#[tokio::test]
async fn member_reach_and_live_stream_hide_subagent_messages_and_runs() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let (public_msg, secret_sub_msg, sub_run) =
        seed_member_isolation_fixtures(&store).await.unwrap();

    let member_reach = ProjectReach::Only(BTreeSet::from(["alpha".to_string()]));
    let visible = reach::read_messages(
        store.as_ref(),
        &member_reach,
        ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].seq, public_msg.seq);

    let direct_sub = reach::read_messages(
        store.as_ref(),
        &member_reach,
        ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some("subagent:sub-secret".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(direct_sub.len(), 0);

    let runs = reach::query_dispatch_runs(
        store.as_ref(),
        &member_reach,
        DispatchRunFilter {
            project_slug: Some("alpha".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(runs.len(), 0);

    let scope = MemberScope {
        member_id: "mem-1".to_string(),
        display_name: "External Contributor".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Contributor)]),
    };
    assert!(
        scope
            .sees(store.as_ref(), &HubEvent::MessagePosted(public_msg))
            .await
            .unwrap()
    );
    for hidden in [
        HubEvent::MessagePosted(secret_sub_msg.clone()),
        HubEvent::MessageUpdated(secret_sub_msg),
        HubEvent::TypingUpdated {
            project_slug: "alpha".to_string(),
            channel: "subagent:sub-secret".to_string(),
            agent_id: "worker-a".to_string(),
            typing: true,
            status: None,
            expires_at: None,
        },
        HubEvent::RunUpdated(sub_run),
        HubEvent::RunEvent {
            project_slug: "alpha".to_string(),
            scope_key: "subagent:sub-secret".to_string(),
            agent_id: "worker-a".to_string(),
            event: RunEvent {
                run_id: "drun-sub-secret".to_string(),
                seq: 1,
                ts: now_rfc3339(),
                data: RunEventData::Text {
                    text: "secret".to_string(),
                },
            },
        },
    ] {
        assert!(
            !scope.sees(store.as_ref(), &hidden).await.unwrap(),
            "member must not see {hidden:?}"
        );
    }
}

#[tokio::test]
async fn unscoped_bridge_wait_ignores_subagent_channel_backlog_and_live_messages() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("worker-a", AgentRole::Agent)))
        .await
        .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // Post a subagent kickoff targeting @worker-a in backlog before bridge_wait starts.
    store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "subagent:sub-9999".to_string(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "@worker-a delegated subagent work".to_string(),
            mentions: vec!["worker-a".to_string()],
            source: MessageSource::System,
            external_ref: Some("subagent-work:sub-9999".to_string()),
        })
        .await
        .unwrap();

    // Also post a live subagent message while bridge_wait is parked — it must NOT wake it,
    // whereas a normal #general mention right after DOES wake it.
    let store_bg = Arc::clone(&store);
    let poster = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        let _ = store_bg
            .post_message(PostMessage {
                project_slug: "alpha".to_string(),
                channel: "subagent:sub-8888".to_string(),
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_display: Some("Bridge".to_string()),
                author_role: Some(AgentRole::Agent),
                body: "@worker-a another subagent kickoff".to_string(),
                mentions: vec!["worker-a".to_string()],
                source: MessageSource::System,
                external_ref: Some("subagent-work:sub-8888".to_string()),
            })
            .await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        let _ = store_bg
            .post_message(PostMessage {
                project_slug: "alpha".to_string(),
                channel: "general".to_string(),
                author_id: "operator".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Admin),
                body: "@worker-a real interactive ping".to_string(),
                mentions: vec!["worker-a".to_string()],
                source: MessageSource::Web,
                external_ref: None,
            })
            .await;
    });

    let (is_err, waited) = call_tool(
        &client,
        &base,
        "bridge_wait",
        json!({ "since_seq": 0, "mentions_only": true, "timeout_secs": 5 }),
    )
    .await
    .unwrap();
    poster.await.unwrap();
    assert!(!is_err, "{waited}");
    assert_eq!(waited["woke"], true);
    let events = waited["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["data"]["channel"], "general");
    assert_eq!(events[0]["data"]["body"], "@worker-a real interactive ping");
}

#[tokio::test]
async fn member_cannot_probe_subagent_seq_runs_or_post_type_into_subagent_channels() {
    let store = Arc::new(MockStore::new());
    seed_project(&store, "alpha").await.unwrap();
    let (_, secret_sub_msg, sub_run) = seed_member_isolation_fixtures(&store).await.unwrap();

    let scope = MemberScope {
        member_id: "mem-1".to_string(),
        display_name: "External Contributor".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Contributor)]),
    };
    let member_caller = make_caller("member-bot", AgentRole::Agent).with_member(scope.clone());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(member_caller)).await.unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    for (tool, args) in [
        ("bridge_ack", json!({ "seqs": [secret_sub_msg.seq] })),
        ("bridge_ack", json!({ "seq": secret_sub_msg.seq })),
        (
            "bridge_post",
            json!({
                "project_slug": "alpha",
                "channel": "subagent:sub-secret",
                "body": "member inject"
            }),
        ),
        (
            "bridge_typing",
            json!({
                "project_slug": "alpha",
                "channel": "subagent:sub-secret",
                "typing": true
            }),
        ),
    ] {
        let (is_err, payload) = call_tool(&client, &base, tool, args).await.unwrap();
        assert!(is_err, "member must be forbidden on {tool}: {payload}");
        assert_eq!(payload["code"], "forbidden", "{tool}: {payload}");
    }

    let mut sub_route = sample_session_route("route-sub-secret", "alpha", "worker-a");
    sub_route.scope_key = "subagent:sub-secret".to_string();
    sub_route.reply_channel = "subagent:sub-secret".to_string();
    store.seed_session_route(sub_route).unwrap();

    let run_auth = authorize_member(
        store.as_ref(),
        "member-bot",
        &scope,
        MemberAccess::Project(ProjectFrom::Run, MemberRole::Contributor),
        &[("id".to_string(), json!(sub_run.id))],
        &[],
    )
    .await;
    assert_eq!(run_auth, Err(BridgeError::Forbidden));

    let route_auth = authorize_member(
        store.as_ref(),
        "member-bot",
        &scope,
        MemberAccess::Project(ProjectFrom::Route, MemberRole::Contributor),
        &[("id".to_string(), json!("route-sub-secret"))],
        &[],
    )
    .await;
    assert_eq!(route_auth, Err(BridgeError::Forbidden));
}
