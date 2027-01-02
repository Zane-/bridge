//! End-to-end tests for repeatable multi-agent Goal Meetings, kickoff/empty-queue planning,
//! checklist step sign-off loops, daily budget auto-resume, experiment-to-memory capture, and
//! Goal REST routes.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, ensure};
use bridge_connectors::{CommandRunner, GitHubBridge};
use bridge_core::{
    AddGoalLink, AgentRole, ApprovalFilter, ApprovalState, BridgeStore, ClaimDispatch,
    CompleteDispatchRun, CreateGoal, CreateItem, CreateMilestone, CreateToken, DispatchRunState,
    GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX, GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_RECAP_EXTERNAL_REF_PREFIX, GOAL_PLAN_EXTERNAL_REF_PREFIX,
    GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX, GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX,
    GOAL_STEP_SIGNOFF_ACTION_KIND, GOAL_STEP_SIGNOFF_APPROVE_OPTION,
    GOAL_STEP_SIGNOFF_ITERATE_OPTION, GoalAutonomyLevel, GoalCheckinCadence, GoalChecklistItem,
    GoalCrewMember, GoalCrewRole, GoalEvidenceSource, GoalKind, GoalLinkKind, GoalMeetingPostMode,
    GoalMeetingRecap, GoalMeetingScheduleKind, GoalMeetingStatus, GoalStatus, GoalStopReason,
    HubEvent, ItemKind, ItemStatus, MemberRole, MemoryFilter, MemoryRecallMode, MessageSource,
    PermissionProfile, PostMessage, Priority, ReadMessagesFilter, RegisterAgent, SessionState,
    THREAD_TAG_GOAL_MEETING, UpdateGoal, UpdateGoalAutonomy, UpdateItem, UpdateThread,
    UpsertGoalMeetingConfig, UpsertProject, now_utc, thread_channel, utc_date_key,
};
use bridge_server::{
    AppState, AuthConfig, BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeHooks,
    GitHubBridgeStatus, build_router,
    goal_checkins::run_goal_checkin_worker,
    goal_meetings::{
        run_daily_auto_resume_for_date, run_goal_meetings_worker, run_meetings_sweep_once,
    },
};
use bridge_store::SqliteStore;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::common::FakeCommandRunner;

struct MeetingsTestServer {
    base_url: String,
    state: AppState,
    store: Arc<dyn BridgeStore>,
    client: Client,
    shutdown_tx: watch::Sender<bool>,
    server_handle: JoinHandle<()>,
    checkin_worker_handle: JoinHandle<()>,
    meetings_worker_handle: JoinHandle<()>,
}

impl MeetingsTestServer {
    async fn spawn() -> Result<Self> {
        let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
        let gh_runner = Arc::new(FakeCommandRunner::new(Vec::new()));
        let gh_bridge = Arc::new(GitHubBridge::new(
            Arc::clone(&store),
            Arc::clone(&gh_runner) as Arc<dyn CommandRunner>,
        ));
        let bridges = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: false,
                connected: false,
                repo: None,
                last_sync_at: None,
                error: None,
                main_checks: None,
            },
            DiscordBridgeStatus::default(),
        );
        let build_leases = Arc::new(bridge_server::BuildLeaseService::new_for_test(8, 15.0, 0.0));
        let hooks = Arc::new(
            GitHubBridgeHooks::new(Arc::clone(&store), gh_bridge, None, bridges.clone())
                .with_build_leases(Arc::clone(&build_leases)),
        );
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base_url = format!("http://{}", listener.local_addr()?);
        let state = AppState::new(
            Arc::clone(&store),
            hooks,
            AuthConfig::fail_closed(),
            bridges,
            base_url.clone(),
        )
        .with_build_leases(build_leases);

        let checkin_state = state.clone();
        let checkin_rx = shutdown_rx.clone();
        let checkin_worker_handle = tokio::spawn(async move {
            run_goal_checkin_worker(checkin_state, checkin_rx).await;
        });

        let meetings_state = state.clone();
        let meetings_rx = shutdown_rx.clone();
        let meetings_worker_handle = tokio::spawn(async move {
            run_goal_meetings_worker(meetings_state, meetings_rx).await;
        });

        let router = build_router(state.clone());
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        Ok(Self {
            base_url,
            state,
            store,
            client: Client::builder().no_proxy().build()?,
            shutdown_tx,
            server_handle,
            checkin_worker_handle,
            meetings_worker_handle,
        })
    }

    async fn mint_token(&self, agent_id: &str, role: AgentRole) -> Result<String> {
        let tok = self
            .store
            .create_token(CreateToken {
                name: format!("{agent_id}-{role}"),
                agent_id: agent_id.to_string(),
                role,
                model: None,
            })
            .await?;
        Ok(tok.plaintext)
    }

    async fn setup_project_and_agents(&self, slug: &str) -> Result<()> {
        self.store
            .upsert_project(UpsertProject {
                slug: slug.to_string(),
                name: slug.to_string(),
                repo: None,
                default_branch: Some("main".to_string()),
                goal: Some("Ship reliably".to_string()),
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await?;
        for (agent_id, model) in [("lead-a", "claude-opus-5"), ("critic-b", "gemini-3-pro")] {
            self.store
                .register_agent(RegisterAgent {
                    agent_id: agent_id.to_string(),
                    display_name: agent_id.to_string(),
                    model: model.to_string(),
                    environment: "mac".to_string(),
                    capabilities: Vec::new(),
                    avatar_url: None,
                })
                .await?;
        }
        Ok(())
    }

    async fn simulate_agent_turn(
        &self,
        project_slug: &str,
        thread_id: &str,
        agent_id: &str,
        trigger_seq: i64,
        reply_body: &str,
    ) -> Result<()> {
        let scope = thread_channel(thread_id);
        let claimed = self
            .store
            .claim_dispatch(ClaimDispatch {
                agent_id: agent_id.to_string(),
                project_slug: project_slug.to_string(),
                scope_key: scope.clone(),
                reply_channel: scope.clone(),
                runtime: "test".to_string(),
                permission_profile: PermissionProfile::ReadReviewReply,
                trigger_seq,
                trigger_source: MessageSource::System,
                trigger_author_id: "bridge".to_string(),
                trigger_author_role: Some(AgentRole::Agent),
                worker_id: format!("w-{agent_id}-{trigger_seq}"),
                cwd: "/tmp".to_string(),
                worktree_branch: None,
                preassigned_session_id: None,
                force_rotate: false,
                streams_events: false,
                coalesced_seqs: Vec::new(),
            })
            .await?;
        let Some(run) = claimed.run else {
            anyhow::bail!(
                "expected claimed run for {agent_id} (claimed={}, reason={:?})",
                claimed.claimed,
                claimed.reason
            );
        };
        let reply = self
            .store
            .post_session_message(
                PostMessage {
                    project_slug: project_slug.to_string(),
                    channel: scope,
                    author_id: agent_id.to_string(),
                    author_display: None,
                    author_role: Some(AgentRole::Agent),
                    body: reply_body.to_string(),
                    mentions: Vec::new(),
                    source: MessageSource::Mcp,
                    external_ref: None,
                },
                &run.id,
            )
            .await?;
        self.store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::Succeeded,
                session_state: SessionState::Idle,
                session_id: None,
                clear_session_id: false,
                last_dispatched_seq: Some(reply.seq),
                human_triggered: false,
                summary: Some(reply_body.to_string()),
                error: None,
                expected_agent_id: None,
                expected_worker_id: None,
                worktree_branch: None,
                usage: None,
            })
            .await?;
        Ok(())
    }

    async fn wait_for_external_ref(&self, ext_ref: &str) -> Result<bridge_core::Message> {
        for _ in 0..120 {
            if let Some(msg) = self.store.message_by_external_ref(ext_ref).await? {
                return Ok(msg);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        anyhow::bail!("timed out waiting for message with external_ref '{ext_ref}'")
    }
}

impl Drop for MeetingsTestServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.meetings_worker_handle.abort();
        self.checkin_worker_handle.abort();
        self.server_handle.abort();
    }
}

#[tokio::test]
async fn meeting_config_crud_admin_auth_links_autonomy_wake_and_experiment_memory() -> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("demo").await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;
    let agent = srv.mint_token("lead-a", AgentRole::Agent).await?;
    let viewer = srv.mint_token("observer", AgentRole::ReadOnly).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "demo".into(),
            title: "Ship autonomous loop".into(),
            statement: "Complete all checklist items cleanly".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "step-1".into(),
                text: "Build meeting state machine".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(20),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;

    // Non-admin must be rejected from admin-only endpoints (403 Forbidden).
    for (method, path, payload) in [
        (
            "POST",
            format!("/api/goals/{}/meeting-configs", goal.id),
            json!({ "title": "Sync", "schedule_kind": "manual" }),
        ),
        (
            "POST",
            format!("/api/goals/{}/meetings/start", goal.id),
            json!({}),
        ),
        ("POST", format!("/api/goals/{}/plan", goal.id), json!({})),
        (
            "PATCH",
            format!("/api/goals/{}/autonomy", goal.id),
            json!({ "auto_drive": true }),
        ),
    ] {
        let req = match method {
            "POST" => srv.client.post(format!("{}{path}", srv.base_url)),
            "PATCH" => srv.client.patch(format!("{}{path}", srv.base_url)),
            _ => unreachable!(),
        };
        let resp = req.bearer_auth(&agent).json(&payload).send().await?;
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "agent must not call {method} {path}"
        );
    }

    // Admin creates a repeatable Interval meeting config.
    let create_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meeting-configs",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({
            "title": "Crew Strategy Sync",
            "enabled": true,
            "schedule_kind": "interval",
            "interval_mins": 180,
            "participants": [
                { "agent_id": "lead-a", "role": "lead" },
                { "agent_id": "critic-b", "role": "critic" }
            ],
            "scribe_agent_id": "lead-a",
            "agenda_prompt": "Review blockers and split next wave.",
            "discussion_rounds": 2,
            "max_turns": 8,
            "allow_actions": true,
            "post_mode": "linked_thread_with_recap"
        }))
        .send()
        .await?;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created_cfg: Value = create_resp.json().await?;
    let cfg_id = created_cfg["id"].as_str().expect("config id").to_string();
    assert_eq!(created_cfg["interval_mins"], 180);
    assert_eq!(created_cfg["enabled"], true);

    // Viewer can list meeting configs.
    let list_resp = srv
        .client
        .get(format!(
            "{}/api/goals/{}/meeting-configs",
            srv.base_url, goal.id
        ))
        .bearer_auth(&viewer)
        .send()
        .await?;
    assert_eq!(list_resp.status(), StatusCode::OK);
    let cfgs: Vec<Value> = list_resp.json().await?;
    assert_eq!(cfgs.len(), 1);

    // Partial PATCH preserves omitted fields (interval_mins stays 180).
    let patch_resp = srv
        .client
        .patch(format!(
            "{}/api/goals/{}/meeting-configs/{cfg_id}",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({ "enabled": false }))
        .send()
        .await?;
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patched: Value = patch_resp.json().await?;
    assert_eq!(patched["enabled"], false);
    assert_eq!(patched["interval_mins"], 180);
    assert_eq!(patched["scribe_agent_id"], "lead-a");

    // Non-admin cannot PATCH or DELETE meeting configs.
    assert_eq!(
        srv.client
            .patch(format!(
                "{}/api/goals/{}/meeting-configs/{cfg_id}",
                srv.base_url, goal.id
            ))
            .bearer_auth(&agent)
            .json(&json!({ "enabled": true }))
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.client
            .delete(format!(
                "{}/api/goals/{}/meeting-configs/{cfg_id}",
                srv.base_url, goal.id
            ))
            .bearer_auth(&agent)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );

    // Admin DELETEs the meeting config.
    let del_resp = srv
        .client
        .delete(format!(
            "{}/api/goals/{}/meeting-configs/{cfg_id}",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .send()
        .await?;
    assert_eq!(del_resp.status(), StatusCode::OK);
    let del_body: Value = del_resp.json().await?;
    assert_eq!(del_body["deleted"], true);
    assert_eq!(del_body["config_id"], cfg_id);

    // POST /api/goals/{id}/links accepts checklist_item_id.
    let item = srv
        .store
        .create_item(CreateItem {
            project_slug: "demo".into(),
            external_id: None,
            title: "Task for step 1".into(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Ready),
            priority: Priority::P1,
            description: String::new(),
            author_id: "operator".into(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;
    let link_resp = srv
        .client
        .post(format!("{}/api/goals/{}/links", srv.base_url, goal.id))
        .bearer_auth(&agent)
        .json(&json!({
            "target_kind": "item",
            "target_id": item.id,
            "checklist_item_id": "step-1"
        }))
        .send()
        .await?;
    assert_eq!(link_resp.status(), StatusCode::CREATED);
    let link_val: Value = link_resp.json().await?;
    assert_eq!(link_val["checklist_item_id"], "step-1");

    // Enabling auto_drive via PATCH /api/goals/{id}/autonomy wakes work_queue_wake.
    let notified = srv.state.work_queue_wake.notified();
    let auto_resp = srv
        .client
        .patch(format!("{}/api/goals/{}/autonomy", srv.base_url, goal.id))
        .bearer_auth(&admin)
        .json(&json!({
            "autonomy_level": "plan_and_build",
            "auto_drive": true,
            "auto_resume_daily": true,
            "max_concurrent_tasks": 3
        }))
        .send()
        .await?;
    assert_eq!(auto_resp.status(), StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(1), notified)
        .await
        .expect("work_queue_wake should be notified when auto_drive is enabled");

    // POST /api/goals/{id}/experiments auto-captures Ambient ProjectMemory on discarded & kept.
    let disc_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/experiments",
            srv.base_url, goal.id
        ))
        .bearer_auth(&agent)
        .json(&json!({
            "title": "Unbounded cache experiment",
            "hypothesis": "Skip eviction to save CPU",
            "status": "discarded",
            "baseline_value": 100.0,
            "result_value": 145.0,
            "outcome_notes": "Memory spiked 4x under load; always keep bounded LRU."
        }))
        .send()
        .await?;
    assert_eq!(disc_resp.status(), StatusCode::CREATED);
    let disc_exp: Value = disc_resp.json().await?;
    let gotcha_mem_id = disc_exp["memory_id"]
        .as_str()
        .expect("discarded experiment should auto-capture memory")
        .to_string();
    let gotcha_mem = srv
        .store
        .get_memory(&gotcha_mem_id)
        .await?
        .expect("stored gotcha memory");
    assert_eq!(gotcha_mem.kind, "gotcha");
    assert_eq!(gotcha_mem.recall, MemoryRecallMode::Ambient);
    assert!(
        gotcha_mem
            .links
            .iter()
            .any(|l| l.target == format!("goal:{}", goal.id))
    );

    // Re-upserting the same experiment must NOT create a duplicate memory.
    let reupsert_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/experiments",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({
            "id": disc_exp["id"],
            "title": "Unbounded cache experiment",
            "hypothesis": "Skip eviction to save CPU",
            "status": "discarded",
            "outcome_notes": "Updated notes"
        }))
        .send()
        .await?;
    assert_eq!(reupsert_resp.status(), StatusCode::OK);
    let reupserted: Value = reupsert_resp.json().await?;
    assert_eq!(reupserted["memory_id"], gotcha_mem_id);

    // Kept experiment creates a `decision` memory.
    let kept_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/experiments",
            srv.base_url, goal.id
        ))
        .bearer_auth(&agent)
        .json(&json!({
            "title": "Prepared statement pool",
            "hypothesis": "Reuse prepared queries",
            "status": "kept",
            "baseline_value": 100.0,
            "result_value": 42.0,
            "outcome_notes": "Cut query latency by 58% with zero regressions."
        }))
        .send()
        .await?;
    assert_eq!(kept_resp.status(), StatusCode::CREATED);
    let kept_exp: Value = kept_resp.json().await?;
    let dec_mem_id = kept_exp["memory_id"]
        .as_str()
        .expect("kept experiment should auto-capture decision memory")
        .to_string();
    let dec_mem = srv
        .store
        .get_memory(&dec_mem_id)
        .await?
        .expect("stored decision memory");
    assert_eq!(dec_mem.kind, "decision");
    assert_eq!(dec_mem.recall, MemoryRecallMode::Ambient);

    let all_mems = srv
        .store
        .list_memories(MemoryFilter {
            project_slug: Some("demo".into()),
            ..Default::default()
        })
        .await?;
    assert_eq!(all_mems.len(), 2, "must not duplicate experiment memories");
    Ok(())
}

#[tokio::test]
async fn sequential_meeting_advances_exits_early_on_converged_commits_and_posts_recap() -> Result<()>
{
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("studio").await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "studio".into(),
            title: "Cut cold start latency".into(),
            statement: "Drop startup below 250ms".into(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: Some("startup".into()),
            metric_unit: Some("ms".into()),
            direction: Some(bridge_core::GoalDirection::Lower),
            verify_suite: None,
            baseline_value: Some(800.0),
            target_value: Some(250.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(30),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;
    let tracking_tid = goal.thread_id.clone().expect("goal tracking thread");

    // Start a 3-round, 2-agent meeting so we can prove Round 2 `[CONVERGED]` skips Round 3!
    let start_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/start",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({
            "title": "Architecture Sync",
            "agenda_prompt": "Agree on startup bottlenecks and split work.",
            "participants": [
                { "agent_id": "lead-a", "role": "lead" },
                { "agent_id": "critic-b", "role": "critic" }
            ],
            "scribe_agent_id": "lead-a",
            "discussion_rounds": 3,
            "max_turns": 10,
            "allow_actions": true,
            "post_mode": "linked_thread_with_recap"
        }))
        .send()
        .await?;
    assert_eq!(start_resp.status(), StatusCode::CREATED);
    let meeting: Value = start_resp.json().await?;
    let mid = meeting["id"].as_str().expect("meeting id").to_string();
    let transcript_tid = meeting["transcript_thread_id"]
        .as_str()
        .expect("dedicated transcript thread")
        .to_string();
    assert_ne!(transcript_tid, tracking_tid);

    // Verify dedicated meeting thread metadata and goal link.
    let thread = srv.store.get_thread(&transcript_tid).await?;
    assert_eq!(thread.category, "goals");
    assert!(thread.tags.iter().any(|t| t == THREAD_TAG_GOAL_MEETING));

    // Concurrent meeting start on same goal must fail with 409 Conflict.
    let dup_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/start",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(dup_resp.status(), StatusCode::CONFLICT);

    // Round 1, Speaker 0 (`lead-a` only).
    let r1s0 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mid}:r1:s0"
        ))
        .await?;
    assert_eq!(r1s0.mentions, vec!["lead-a"]);
    srv.simulate_agent_turn(
        "studio",
        &transcript_tid,
        "lead-a",
        r1s0.seq,
        "Lazy-loading index metadata cuts 350ms immediately.",
    )
    .await?;

    // Round 1, Speaker 1 (`critic-b` only).
    let r1s1 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mid}:r1:s1"
        ))
        .await?;
    assert_eq!(r1s1.mentions, vec!["critic-b"]);
    srv.simulate_agent_turn(
        "studio",
        &transcript_tid,
        "critic-b",
        r1s1.seq,
        "Agreed, plus add a cold-start benchmark fixture first.",
    )
    .await?;

    // Round 2, Speaker 0 (`lead-a` signals `[CONVERGED]`).
    let r2s0 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mid}:r2:s0"
        ))
        .await?;
    assert_eq!(r2s0.mentions, vec!["lead-a"]);
    srv.simulate_agent_turn(
        "studio",
        &transcript_tid,
        "lead-a",
        r2s0.seq,
        "Great split: I will create the fixture and lazy loader tasks. [CONVERGED]",
    )
    .await?;

    // Round 2, Speaker 1 (`critic-b` also signals `[CONVERGED]` -> must skip Round 3!).
    let r2s1 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mid}:r2:s1"
        ))
        .await?;
    assert_eq!(r2s1.mentions, vec!["critic-b"]);
    srv.simulate_agent_turn(
        "studio",
        &transcript_tid,
        "critic-b",
        r2s1.seq,
        "Aligned on both tasks. [CONVERGED]",
    )
    .await?;

    // Scribe Commit turn (`goal-meeting-commit:<mid>`) mentioning ONLY `lead-a`!
    let commit_msg = srv
        .wait_for_external_ref(&format!("{GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX}{mid}"))
        .await?;
    assert_eq!(commit_msg.mentions, vec!["lead-a"]);
    assert!(
        srv.store
            .message_by_external_ref(&format!(
                "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mid}:r3:s0"
            ))
            .await?
            .is_none(),
        "Round 3 must be skipped after Round 2 convergence"
    );

    // Scribe finishes without calling `bridge_goal_meeting_finalize`: fallback recap must work
    // AND notify `work_queue_wake`!
    let wake = srv.state.work_queue_wake.notified();
    srv.simulate_agent_turn(
        "studio",
        &transcript_tid,
        "lead-a",
        commit_msg.seq,
        "Summary:\nAligned on lazy index loading and cold-start benchmark fixture.\n\n**Decisions**\n- Defer index hydration until first query\n\n**Tasks Created**\n- Add startup benchmark\n- Lazy-load index metadata\n\n**Blockers**\n- None\n\n**Needs You**\n- Confirm target hardware profile",
    )
    .await?;

    tokio::time::timeout(Duration::from_secs(3), wake)
        .await
        .expect("work_queue_wake must be notified after meeting finalization");

    // Wait for meeting row to finalize.
    let mut completed = None;
    for _ in 0..80 {
        if let Some(m) = srv.store.get_goal_meeting(&mid).await?
            && m.status == GoalMeetingStatus::Completed
            && m.recap_message_seq.is_some()
        {
            completed = Some(m);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let completed = completed.expect("meeting should reach Completed with recap_message_seq");
    assert_eq!(completed.turns_taken, 5);
    let recap = completed.recap.expect("structured fallback recap");
    assert!(recap.summary.contains("lazy index loading"));
    assert_eq!(
        recap.decisions,
        vec!["Defer index hydration until first query"]
    );
    assert_eq!(
        recap.tasks_created,
        vec!["Add startup benchmark", "Lazy-load index metadata"]
    );

    // Verify Recap card posted into Goal's main tracking thread with clickable transcript link.
    let tracking_msgs = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("studio".into()),
            channel: Some(thread_channel(&tracking_tid)),
            ..Default::default()
        })
        .await?;
    let recap_msg = tracking_msgs
        .iter()
        .find(|m| Some(m.seq) == completed.recap_message_seq)
        .expect("recap message in goal tracking thread");
    assert!(recap_msg.body.contains("[Meeting Recap]"));
    assert!(recap_msg.body.contains(&format!(
        "[Full transcript](bridge://thread/{transcript_tid})"
    )));
    assert!(recap_msg.body.contains("Defer index hydration"));

    // Verify explicit `finalize_goal_meeting` (as called by MCP) ALSO triggers Recap card posting.
    let start2 = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/start",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({ "title": "Followup Sync" }))
        .send()
        .await?;
    assert_eq!(start2.status(), StatusCode::CREATED);
    let m2: Value = start2.json().await?;
    let mid2 = m2["id"].as_str().expect("m2 id").to_string();
    srv.store
        .finalize_goal_meeting(
            &mid2,
            GoalMeetingRecap {
                summary: "Explicit MCP finalization summary.".into(),
                decisions: vec!["Ship v2".into()],
                tasks_created: vec!["task-99".into()],
                ..Default::default()
            },
            None,
        )
        .await?;
    let recap2 = srv
        .wait_for_external_ref(&format!("goal-meeting-recap:{mid2}"))
        .await?;
    assert!(recap2.body.contains("Explicit MCP finalization summary."));

    // Verify cancel endpoint cancels an active meeting cleanly.
    let start3 = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/start",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({ "title": "Cancelable Sync" }))
        .send()
        .await?;
    assert_eq!(start3.status(), StatusCode::CREATED);
    let m3: Value = start3.json().await?;
    let mid3 = m3["id"].as_str().expect("m3 id").to_string();
    let cancel_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/{mid3}/cancel",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({ "reason": "No longer needed" }))
        .send()
        .await?;
    assert_eq!(cancel_resp.status(), StatusCode::OK);
    let cancelled: Value = cancel_resp.json().await?;
    assert_eq!(cancelled["status"], "cancelled");
    Ok(())
}

#[tokio::test]
async fn kickoff_planning_and_empty_queue_replanning_with_cooldown() -> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("planner").await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;

    // 1. Advise goal rejects POST /plan with 409 Conflict.
    let advise_goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "planner".into(),
            title: "Read-only advisory goal".into(),
            statement: "Advise only".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "c1".into(),
                text: "Audit".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(15),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;
    srv.store
        .set_goal_autonomy(
            &advise_goal.id,
            UpdateGoalAutonomy {
                autonomy_level: Some(GoalAutonomyLevel::Advise),
                ..Default::default()
            },
        )
        .await?;
    let advise_plan = srv
        .client
        .post(format!(
            "{}/api/goals/{}/plan",
            srv.base_url, advise_goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(advise_plan.status(), StatusCode::CONFLICT);

    // 2. PlanAndBuild goal with no meeting configs triggers solo `goal-plan:` turn.
    let solo_goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "planner".into(),
            title: "Solo planning goal".into(),
            statement: "Decompose into tasks".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "c1".into(),
                text: "Deliver".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(15),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;
    let solo_plan = srv
        .client
        .post(format!("{}/api/goals/{}/plan", srv.base_url, solo_goal.id))
        .bearer_auth(&admin)
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(solo_plan.status(), StatusCode::OK);
    let solo_body: Value = solo_plan.json().await?;
    assert_eq!(solo_body["triggered"], true);
    assert!(solo_body["message_seq"].as_i64().is_some());
    assert!(solo_body["meeting_id"].is_null());

    let solo_tid = solo_goal.thread_id.clone().expect("tracking thread");
    let solo_msgs = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("planner".into()),
            channel: Some(thread_channel(&solo_tid)),
            ..Default::default()
        })
        .await?;
    assert!(solo_msgs.iter().any(|m| {
        m.external_ref
            .as_deref()
            .is_some_and(|r| r.starts_with(GOAL_PLAN_EXTERNAL_REF_PREFIX))
    }));

    // 3. Auto-drive goal with 0 open items & enabled OnQueueEmpty config starts meeting on sweep.
    let auto_goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "planner".into(),
            title: "Auto-replan goal".into(),
            statement: "Keep queue stocked".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "c1".into(),
                text: "Ship wave 2".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(15),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;
    srv.store
        .set_goal_autonomy(
            &auto_goal.id,
            UpdateGoalAutonomy {
                autonomy_level: Some(GoalAutonomyLevel::PlanAndBuild),
                auto_drive: Some(true),
                ..Default::default()
            },
        )
        .await?;
    srv.store
        .upsert_goal_meeting_config(UpsertGoalMeetingConfig {
            id: None,
            goal_id: auto_goal.id.clone(),
            title: "Queue Empty Sync".into(),
            enabled: true,
            schedule_kind: GoalMeetingScheduleKind::OnQueueEmpty,
            interval_mins: None,
            participants: vec![
                GoalCrewMember {
                    agent_id: "lead-a".into(),
                    role: GoalCrewRole::Lead,
                },
                GoalCrewMember {
                    agent_id: "critic-b".into(),
                    role: GoalCrewRole::Critic,
                },
            ],
            scribe_agent_id: Some("lead-a".into()),
            agenda_prompt: "Plan next wave of tasks.".into(),
            discussion_rounds: 2,
            max_turns: 8,
            allow_actions: true,
            post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
        })
        .await?;

    // Also create a busy auto-drive goal WITH an open milestone-linked task -> must NOT replan!
    let busy_goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "planner".into(),
            title: "Busy goal".into(),
            statement: "Has open milestone work".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "c1".into(),
                text: "Finish task".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(15),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;
    srv.store
        .set_goal_autonomy(
            &busy_goal.id,
            UpdateGoalAutonomy {
                autonomy_level: Some(GoalAutonomyLevel::PlanAndBuild),
                auto_drive: Some(true),
                ..Default::default()
            },
        )
        .await?;
    let ms = srv
        .store
        .create_milestone(CreateMilestone {
            project_slug: "planner".into(),
            title: "Wave 1".into(),
            description: String::new(),
            status: None,
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "operator".into(),
        })
        .await?;
    srv.store
        .add_goal_link(AddGoalLink {
            goal_id: busy_goal.id.clone(),
            target_kind: GoalLinkKind::Milestone,
            target_id: ms.id.clone(),
            checklist_item_id: None,
            created_by: "operator".into(),
        })
        .await?;
    srv.store
        .create_item(CreateItem {
            project_slug: "planner".into(),
            external_id: None,
            title: "Active milestone task".into(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Ready),
            priority: Priority::P1,
            description: String::new(),
            author_id: "operator".into(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: Some(ms.id.clone()),
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;

    run_meetings_sweep_once(&srv.state).await;

    let auto_meetings = srv.store.list_goal_meetings(&auto_goal.id, 10).await?;
    assert_eq!(
        auto_meetings.len(),
        1,
        "empty-queue auto_drive goal must start its OnQueueEmpty meeting"
    );
    assert_eq!(auto_meetings[0].status, GoalMeetingStatus::Discussing);

    let busy_tid = busy_goal.thread_id.expect("busy thread");
    let busy_msgs = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("planner".into()),
            channel: Some(thread_channel(&busy_tid)),
            ..Default::default()
        })
        .await?;
    assert!(
        busy_msgs.is_empty(),
        "goal with open milestone-linked task must NOT trigger empty-queue replanning"
    );
    Ok(())
}

#[tokio::test]
async fn step_signoff_request_iteration_posts_feedback_and_approve_checks_off_and_fires_met()
-> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("signoff").await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;
    let agent = srv.mint_token("lead-a", AgentRole::Agent).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "signoff".into(),
            title: "Launch dark mode".into(),
            statement: "Every view polished".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![
                GoalChecklistItem {
                    id: "step-a".into(),
                    text: "Theme palette tokens".into(),
                    done: false,
                    proof: None,
                },
                GoalChecklistItem {
                    id: "step-b".into(),
                    text: "Accessibility contrast check".into(),
                    done: false,
                    proof: None,
                },
            ],
            daily_turn_budget: Some(20),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;
    srv.store
        .set_goal_autonomy(
            &goal.id,
            UpdateGoalAutonomy {
                crew: Some(vec![GoalCrewMember {
                    agent_id: "lead-a".into(),
                    role: GoalCrewRole::Lead,
                }]),
                ..Default::default()
            },
        )
        .await?;

    // 1. Agent submits step-a -> Request iteration -> feedback message wakes lead-a.
    let sub1_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/step-submissions",
            srv.base_url, goal.id
        ))
        .bearer_auth(&agent)
        .json(&json!({
            "checklist_item_id": "step-a",
            "summary": "Added dark palette tokens across core views.",
            "proof": "commit abc1234"
        }))
        .send()
        .await?;
    assert_eq!(sub1_resp.status(), StatusCode::CREATED);
    let sub1: Value = sub1_resp.json().await?;
    let sub1_id = sub1["id"].as_str().expect("sub1 id").to_string();
    let aid1 = sub1["approval_id"]
        .as_str()
        .expect("approval_id")
        .to_string();

    let decide_iter = srv
        .client
        .post(format!("{}/api/approvals/{aid1}/decide", srv.base_url))
        .bearer_auth(&admin)
        .json(&json!({
            "selected_options": [GOAL_STEP_SIGNOFF_ITERATE_OPTION],
            "note": "Contrast on secondary badges is still too low."
        }))
        .send()
        .await?;
    assert_eq!(decide_iter.status(), StatusCode::OK);

    let feedback_msg = srv
        .wait_for_external_ref(&format!(
            "{GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX}{sub1_id}"
        ))
        .await?;
    assert!(
        feedback_msg
            .body
            .contains("Contrast on secondary badges is still too low.")
    );
    assert!(feedback_msg.mentions.iter().any(|m| m == "lead-a"));

    let goal_after_iter = srv.store.get_goal(&goal.id).await?.expect("goal");
    assert!(!goal_after_iter.checklist[0].done);

    // 2. Agent re-submits step-a -> Approve -> checks off step-a + records Checklist evidence.
    let sub2_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/step-submissions",
            srv.base_url, goal.id
        ))
        .bearer_auth(&agent)
        .json(&json!({
            "checklist_item_id": "step-a",
            "summary": "Fixed badge contrast to 7:1 AA+.",
            "proof": "commit def5678"
        }))
        .send()
        .await?;
    assert_eq!(sub2_resp.status(), StatusCode::CREATED);
    let sub2: Value = sub2_resp.json().await?;
    let aid2 = sub2["approval_id"].as_str().expect("aid2").to_string();

    let decide_ok1 = srv
        .client
        .post(format!("{}/api/approvals/{aid2}/decide", srv.base_url))
        .bearer_auth(&admin)
        .json(&json!({ "selected_options": [GOAL_STEP_SIGNOFF_APPROVE_OPTION] }))
        .send()
        .await?;
    assert_eq!(decide_ok1.status(), StatusCode::OK);

    let mut step_a_done = false;
    for _ in 0..80 {
        if let Some(g) = srv.store.get_goal(&goal.id).await?
            && g.checklist[0].done
        {
            step_a_done = true;
            assert_eq!(g.checklist[0].proof.as_deref(), Some("commit def5678"));
            assert_eq!(g.status, GoalStatus::Active);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    ensure!(step_a_done, "step-a should be checked off after approval");

    let evs = srv
        .store
        .list_goal_evidence(&goal.id, Some(GoalEvidenceSource::Checklist), 10)
        .await?;
    assert!(
        !evs.is_empty(),
        "Checklist audit evidence should be recorded"
    );

    // 3. Submit & approve final step-b -> goal_target_met fires check-in -> goal_met_signoff card!
    let sub3_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/step-submissions",
            srv.base_url, goal.id
        ))
        .bearer_auth(&agent)
        .json(&json!({
            "checklist_item_id": "step-b",
            "summary": "Verified WCAG AA contrast across all screens.",
            "proof": "audit-report-ok"
        }))
        .send()
        .await?;
    assert_eq!(sub3_resp.status(), StatusCode::CREATED);
    let sub3: Value = sub3_resp.json().await?;
    let aid3 = sub3["approval_id"].as_str().expect("aid3").to_string();

    let decide_ok2 = srv
        .client
        .post(format!("{}/api/approvals/{aid3}/decide", srv.base_url))
        .bearer_auth(&admin)
        .json(&json!({ "selected_options": [GOAL_STEP_SIGNOFF_APPROVE_OPTION] }))
        .send()
        .await?;
    assert_eq!(decide_ok2.status(), StatusCode::OK);

    let mut met_card_found = false;
    for _ in 0..100 {
        let g = srv.store.get_goal(&goal.id).await?.expect("goal");
        let cards = srv
            .store
            .list_approvals(ApprovalFilter {
                project_slug: Some("signoff".into()),
                state: Some(ApprovalState::Pending),
                ..Default::default()
            })
            .await?;
        if g.status == GoalStatus::Paused
            && cards.iter().any(|c| c.action_kind == "goal_met_signoff")
        {
            met_card_found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    ensure!(
        met_card_found,
        "approving final checklist step must fire goal check-in and open goal_met_signoff card"
    );
    let step_cards = srv
        .store
        .list_approvals(ApprovalFilter {
            project_slug: Some("signoff".into()),
            ..Default::default()
        })
        .await?;
    assert!(
        step_cards
            .iter()
            .filter(|c| c.action_kind == GOAL_STEP_SIGNOFF_ACTION_KIND)
            .count()
            >= 3
    );
    Ok(())
}

#[tokio::test]
async fn daily_budget_auto_resume_on_utc_rollover_preserves_manual_pauses() -> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("budget").await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;

    let mk_goal = |title: &str| CreateGoal {
        project_slug: "budget".into(),
        title: title.into(),
        statement: "Multi-day autonomy".into(),
        kind: GoalKind::Checklist,
        status: Some(GoalStatus::Active),
        metric_name: None,
        metric_unit: None,
        direction: None,
        verify_suite: None,
        baseline_value: None,
        target_value: None,
        checklist: vec![GoalChecklistItem {
            id: "s1".into(),
            text: "Keep progressing".into(),
            done: false,
            proof: None,
        }],
        daily_turn_budget: Some(1),
        checkin_cadence: Some(GoalCheckinCadence::Manual),
        stop_after_flat_checkins: Some(3),
        thread_id: None,
        created_by: "operator".into(),
    };

    let auto_goal = srv.store.create_goal(mk_goal("Auto-resume goal")).await?;
    let manual_goal = srv.store.create_goal(mk_goal("Manual pause goal")).await?;
    let opt_out_goal = srv.store.create_goal(mk_goal("Opt-out goal")).await?;

    for gid in [&auto_goal.id, &manual_goal.id] {
        srv.store
            .set_goal_autonomy(
                gid,
                UpdateGoalAutonomy {
                    auto_resume_daily: Some(true),
                    ..Default::default()
                },
            )
            .await?;
    }

    // Manually pause `manual_goal` (paused_reason stays None).
    srv.store
        .update_goal(
            &manual_goal.id,
            UpdateGoal {
                status: Some(GoalStatus::Paused),
                ..Default::default()
            },
            "operator",
            true,
        )
        .await?;

    // Burn 1 turn on both `auto_goal` and `opt_out_goal` so check-ins stop with BudgetExhausted.
    for (idx, g) in [&auto_goal, &opt_out_goal].into_iter().enumerate() {
        let tid = g.thread_id.clone().expect("goal thread");
        let seq = i64::try_from(idx + 1).expect("seq");
        srv.simulate_agent_turn("budget", &tid, "lead-a", seq, "Worked today")
            .await?;
        let resp = srv
            .client
            .post(format!("{}/api/goals/{}/checkin", srv.base_url, g.id))
            .bearer_auth(&admin)
            .send()
            .await?;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await?;
        assert_eq!(body["checkin"]["stop_reason"], "budget_exhausted");
    }

    // `auto_goal`: paused with BudgetExhausted, UTC 00:00 note in thread, NO manual Decision card!
    let auto_paused = srv.store.get_goal(&auto_goal.id).await?.expect("auto_goal");
    assert_eq!(auto_paused.status, GoalStatus::Paused);
    assert_eq!(
        auto_paused.paused_reason,
        Some(GoalStopReason::BudgetExhausted)
    );
    let auto_tid = auto_paused.thread_id.clone().expect("auto thread");
    let auto_msgs = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("budget".into()),
            channel: Some(thread_channel(&auto_tid)),
            ..Default::default()
        })
        .await?;
    assert!(
        auto_msgs.iter().any(|m| m.body.contains("UTC 00:00")),
        "auto_resume_daily budget pause must note UTC 00:00 auto-resume"
    );

    let budget_cards = srv
        .store
        .list_approvals(ApprovalFilter {
            project_slug: Some("budget".into()),
            ..Default::default()
        })
        .await?;
    assert!(
        !budget_cards
            .iter()
            .any(|c| c.action_kind == "goal_budget_exhausted"
                && c.target == format!("goal:{}", auto_goal.id)),
        "auto_resume_daily goal must NOT create a manual goal_budget_exhausted Decision card"
    );
    assert!(
        budget_cards
            .iter()
            .any(|c| c.action_kind == "goal_budget_exhausted"
                && c.target == format!("goal:{}", opt_out_goal.id)),
        "non-auto-resume goal MUST still create a manual goal_budget_exhausted Decision card"
    );

    // Same UTC date: must NOT resume yet.
    let today = utc_date_key(now_utc());
    assert_eq!(run_daily_auto_resume_for_date(&srv.state, &today).await, 0);

    // Next UTC day: ONLY `auto_goal` resumes!
    let tomorrow_ts = now_utc()
        .checked_add(jiff::SignedDuration::from_hours(25))
        .expect("tomorrow");
    let tomorrow = utc_date_key(tomorrow_ts);
    let wake = srv.state.work_queue_wake.notified();
    let resumed_count = run_daily_auto_resume_for_date(&srv.state, &tomorrow).await;
    assert_eq!(resumed_count, 1);
    tokio::time::timeout(Duration::from_secs(1), wake)
        .await
        .expect("work_queue_wake should be notified on daily auto-resume");

    let auto_resumed = srv.store.get_goal(&auto_goal.id).await?.expect("auto_goal");
    assert_eq!(auto_resumed.status, GoalStatus::Active);
    assert_eq!(auto_resumed.paused_reason, None);
    assert_eq!(auto_resumed.paused_at, None);

    let auto_msgs_after = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("budget".into()),
            channel: Some(thread_channel(&auto_tid)),
            ..Default::default()
        })
        .await?;
    assert!(
        auto_msgs_after
            .iter()
            .any(|m| m.body.contains("Daily turn budget reset (UTC 00:00)"))
    );

    // Manual pause and opt-out goals remain paused!
    assert_eq!(
        srv.store
            .get_goal(&manual_goal.id)
            .await?
            .expect("manual")
            .status,
        GoalStatus::Paused
    );
    assert_eq!(
        srv.store
            .get_goal(&opt_out_goal.id)
            .await?
            .expect("opt_out")
            .status,
        GoalStatus::Paused
    );
    Ok(())
}

#[tokio::test]
async fn on_merge_meeting_triggers_for_milestone_linked_item() -> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("merges").await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "merges".into(),
            title: "Post-merge review goal".into(),
            statement: "Sync after each milestone PR merges".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "m1".into(),
                text: "Ship milestone".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(20),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;

    srv.store
        .upsert_goal_meeting_config(UpsertGoalMeetingConfig {
            id: None,
            goal_id: goal.id.clone(),
            title: "Post-Merge Sync".into(),
            enabled: true,
            schedule_kind: GoalMeetingScheduleKind::OnMerge,
            interval_mins: None,
            participants: vec![
                GoalCrewMember {
                    agent_id: "lead-a".into(),
                    role: GoalCrewRole::Lead,
                },
                GoalCrewMember {
                    agent_id: "critic-b".into(),
                    role: GoalCrewRole::Critic,
                },
            ],
            scribe_agent_id: Some("lead-a".into()),
            agenda_prompt: "Inspect merged PR and pick next optimization.".into(),
            discussion_rounds: 2,
            max_turns: 8,
            allow_actions: true,
            post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
        })
        .await?;

    let ms = srv
        .store
        .create_milestone(CreateMilestone {
            project_slug: "merges".into(),
            title: "Phase 1".into(),
            description: String::new(),
            status: None,
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "operator".into(),
        })
        .await?;
    srv.store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Milestone,
            target_id: ms.id.clone(),
            checklist_item_id: None,
            created_by: "operator".into(),
        })
        .await?;
    let item = srv
        .store
        .create_item(CreateItem {
            project_slug: "merges".into(),
            external_id: None,
            title: "Milestone PR".into(),
            kind: ItemKind::Pr,
            status: Some(ItemStatus::InReview),
            priority: Priority::P1,
            description: String::new(),
            author_id: "lead-a".into(),
            author_model: None,
            pr_number: Some(42),
            pr_url: None,
            branch: Some("feat/m1".into()),
            head_sha: Some("1111111111111111111111111111111111111111".into()),
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: Some(ms.id.clone()),
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;

    let wake = srv.state.work_queue_wake.notified();
    srv.store
        .update_item(
            &item.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await?;

    tokio::time::timeout(Duration::from_secs(2), wake)
        .await
        .expect("work_queue_wake should be notified on item merge");

    let mut triggered = false;
    for _ in 0..80 {
        let meetings = srv.store.list_goal_meetings(&goal.id, 10).await?;
        if !meetings.is_empty() {
            assert_eq!(meetings[0].title, "Post-Merge Sync");
            assert_eq!(meetings[0].status, GoalMeetingStatus::Discussing);
            triggered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    ensure!(
        triggered,
        "merging a milestone-linked item must trigger OnMerge goal meeting"
    );
    Ok(())
}

/// Verifies Finding #3: a project member updating an existing experiment via
/// `POST /api/goals/{id}/experiments` with body `{"id": exp_id}` passes member auth (checked
/// against `Row::GoalExperiment`), while passing an experiment ID from another project returns 403.
#[tokio::test]
async fn member_can_update_own_project_experiment_and_cannot_update_other_project_experiment()
-> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("alpha").await?;
    srv.setup_project_and_agents("beta").await?;

    let member = srv.store.create_member("alice").await?;
    let member_tok = srv
        .store
        .create_member_token(
            &member.id,
            CreateToken {
                name: "alice-tok".into(),
                agent_id: "alice".into(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?
        .plaintext;
    srv.store
        .set_project_membership(&member.id, "alpha", MemberRole::Contributor)
        .await?;

    let make_goal = |slug: &str, title: &str| CreateGoal {
        project_slug: slug.into(),
        title: title.into(),
        statement: "Track experiments".into(),
        kind: GoalKind::Checklist,
        status: Some(GoalStatus::Active),
        metric_name: None,
        metric_unit: None,
        direction: None,
        verify_suite: None,
        baseline_value: None,
        target_value: None,
        checklist: vec![GoalChecklistItem {
            id: "step-1".into(),
            text: "Ship".into(),
            done: false,
            proof: None,
        }],
        daily_turn_budget: Some(20),
        checkin_cadence: Some(GoalCheckinCadence::Daily),
        stop_after_flat_checkins: Some(3),
        thread_id: None,
        created_by: "operator".into(),
    };
    let goal_alpha = srv
        .store
        .create_goal(make_goal("alpha", "Alpha Goal"))
        .await?;
    let goal_beta = srv
        .store
        .create_goal(make_goal("beta", "Beta Goal"))
        .await?;

    let beta_exp = srv
        .store
        .upsert_goal_experiment(bridge_core::UpsertGoalExperiment {
            id: None,
            goal_id: goal_beta.id.clone(),
            title: "Beta Experiment".into(),
            hypothesis: "Secret hypothesis".into(),
            status: bridge_core::GoalExperimentStatus::Proposed,
            branch: None,
            item_id: None,
            pr_number: None,
            baseline_value: None,
            result_value: None,
            attachment_ids: Vec::new(),
            outcome_notes: None,
            memory_id: None,
            proposed_by: "operator".into(),
        })
        .await?;

    // Member creates an experiment on alpha.
    let create_res = srv
        .client
        .post(format!(
            "{}/api/goals/{}/experiments",
            srv.base_url, goal_alpha.id
        ))
        .bearer_auth(&member_tok)
        .json(&json!({
            "title": "Cache hot queries",
            "hypothesis": "Cuts p95 latency in half",
            "status": "proposed"
        }))
        .send()
        .await?;
    assert_eq!(create_res.status(), StatusCode::CREATED);
    let created: Value = create_res.json().await?;
    let exp_id = created["id"].as_str().expect("experiment id").to_string();

    // Member updates that same experiment using body `"id"` — must succeed (not 403!).
    let update_res = srv
        .client
        .post(format!(
            "{}/api/goals/{}/experiments",
            srv.base_url, goal_alpha.id
        ))
        .bearer_auth(&member_tok)
        .json(&json!({
            "id": exp_id,
            "title": "Cache hot queries",
            "hypothesis": "Cuts p95 latency in half",
            "status": "running",
            "outcome_notes": "Benchmarking now"
        }))
        .send()
        .await?;
    assert_eq!(update_res.status(), StatusCode::OK);
    let updated: Value = update_res.json().await?;
    assert_eq!(updated["id"], exp_id);
    assert_eq!(updated["status"], "running");

    // Member passing another project's experiment ID must be rejected with 403 Forbidden.
    let cross_res = srv
        .client
        .post(format!(
            "{}/api/goals/{}/experiments",
            srv.base_url, goal_alpha.id
        ))
        .bearer_auth(&member_tok)
        .json(&json!({
            "id": beta_exp.id,
            "title": "Cross-project hijack",
            "hypothesis": "Should fail",
            "status": "discarded"
        }))
        .send()
        .await?;
    assert_eq!(cross_res.status(), StatusCode::FORBIDDEN);
    Ok(())
}

/// Verifies Finding #4: for an `Advise` (read-only) goal whose meeting has default
/// `allow_actions = true`, the Scribe Commit turn posts `goal-meeting-discuss:<id>:commit-readonly`
/// and MUST wait for the Scribe's actual Commit turn across sweeps instead of prematurely matching
/// the Scribe's completed Round 1 discussion run.
#[tokio::test]
async fn advise_goal_readonly_scribe_commit_does_not_finalize_prematurely_on_sweep() -> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("advise-proj").await?;
    let admin_tok = srv.mint_token("operator", AgentRole::Admin).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "advise-proj".into(),
            title: "Advise Only Goal".into(),
            statement: "Analyze architecture before editing".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "step-1".into(),
                text: "Document plan".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(30),
            checkin_cadence: Some(GoalCheckinCadence::Daily),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;
    // Explicitly Advise + agent_edits = false.
    srv.store
        .set_goal_autonomy(
            &goal.id,
            UpdateGoalAutonomy {
                autonomy_level: Some(GoalAutonomyLevel::Advise),
                agent_edits: Some(false),
                auto_drive: Some(false),
                ..Default::default()
            },
        )
        .await?;

    // Start a 1-round meeting with default allow_actions = true and Scribe = lead-a.
    let start_res = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/start",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin_tok)
        .json(&json!({
            "title": "Advise Strategy Sync",
            "participants": [
                { "agent_id": "lead-a", "role": "lead" },
                { "agent_id": "critic-b", "role": "critic" }
            ],
            "scribe_agent_id": "lead-a",
            "discussion_rounds": 1,
            "max_turns": 6,
            "allow_actions": true
        }))
        .send()
        .await?;
    assert_eq!(start_res.status(), StatusCode::CREATED);
    let meeting_json: Value = start_res.json().await?;
    let meeting_id = meeting_json["id"].as_str().expect("meeting id").to_string();
    let tid = meeting_json["transcript_thread_id"]
        .as_str()
        .expect("transcript_thread_id")
        .to_string();

    // Round 1, speaker 0 (lead-a) runs and finishes.
    let p0 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{meeting_id}:r1:s0"
        ))
        .await?;
    srv.simulate_agent_turn(
        "advise-proj",
        &tid,
        "lead-a",
        p0.seq,
        "Round 1 proposal from lead-a.",
    )
    .await?;

    // Round 1, speaker 1 (critic-b) runs and finishes.
    let p1 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{meeting_id}:r1:s1"
        ))
        .await?;
    srv.simulate_agent_turn(
        "advise-proj",
        &tid,
        "critic-b",
        p1.seq,
        "Round 1 critique from critic-b.",
    )
    .await?;

    // Wait for read-only Scribe Commit prompt (`goal-meeting-discuss:<id>:commit-readonly`).
    let commit_prompt = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{meeting_id}:commit-readonly"
        ))
        .await?;
    assert!(
        srv.store
            .message_by_external_ref(&format!(
                "{GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX}{meeting_id}"
            ))
            .await?
            .is_none(),
        "Advise goal must NOT post write-enabled goal-meeting-commit prompt"
    );

    // Run a periodic sweep BEFORE lead-a starts the Scribe Commit turn.
    // Previously this matched lead-a's completed Round 1 run and finalized prematurely!
    run_meetings_sweep_once(&srv.state).await;
    let mid = srv
        .store
        .get_goal_meeting(&meeting_id)
        .await?
        .expect("meeting exists");
    assert_eq!(
        mid.status,
        GoalMeetingStatus::Committing,
        "sweep must NOT prematurely finalize read-only Scribe Commit using Round 1 run"
    );

    // Now run lead-a's actual Scribe Commit turn and verify clean completion.
    srv.simulate_agent_turn(
        "advise-proj",
        &tid,
        "lead-a",
        commit_prompt.seq,
        "Final advisory synthesis from Scribe.",
    )
    .await?;

    let mut completed = false;
    for _ in 0..80 {
        if let Some(m) = srv.store.get_goal_meeting(&meeting_id).await?
            && m.status == GoalMeetingStatus::Completed
        {
            assert!(m.recap.is_some());
            assert!(m.recap_message_seq.is_some());
            completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    ensure!(
        completed,
        "meeting must complete after Scribe read-only commit turn finishes"
    );
    Ok(())
}

#[tokio::test]
async fn cross_meeting_cooldown_blocks_back_to_back_interval_configs_while_allowing_manual_start()
-> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("cooldown").await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "cooldown".into(),
            title: "Avoid back-to-back sync storms".into(),
            statement: "Ensure scheduled interval meetings respect cross-meeting cooldown".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "step-1".into(),
                text: "Ship wave 1".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(30),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;

    let cfg_empty = srv
        .store
        .upsert_goal_meeting_config(UpsertGoalMeetingConfig {
            id: None,
            goal_id: goal.id.clone(),
            title: "Queue-Empty Planning Sync".into(),
            enabled: true,
            schedule_kind: GoalMeetingScheduleKind::OnQueueEmpty,
            interval_mins: None,
            participants: vec![
                GoalCrewMember {
                    agent_id: "lead-a".into(),
                    role: GoalCrewRole::Lead,
                },
                GoalCrewMember {
                    agent_id: "critic-b".into(),
                    role: GoalCrewRole::Critic,
                },
            ],
            scribe_agent_id: Some("lead-a".into()),
            agenda_prompt: "Plan next queue wave.".into(),
            discussion_rounds: 1,
            max_turns: 4,
            allow_actions: true,
            post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
        })
        .await?;

    let cfg_interval = srv
        .store
        .upsert_goal_meeting_config(UpsertGoalMeetingConfig {
            id: None,
            goal_id: goal.id.clone(),
            title: "Crew Strategy Sync".into(),
            enabled: true,
            schedule_kind: GoalMeetingScheduleKind::Interval,
            interval_mins: Some(60),
            participants: vec![
                GoalCrewMember {
                    agent_id: "lead-a".into(),
                    role: GoalCrewRole::Lead,
                },
                GoalCrewMember {
                    agent_id: "critic-b".into(),
                    role: GoalCrewRole::Critic,
                },
            ],
            scribe_agent_id: Some("lead-a".into()),
            agenda_prompt: "Review strategy.".into(),
            discussion_rounds: 1,
            max_turns: 4,
            allow_actions: true,
            post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
        })
        .await?;

    // Run & immediately finalize Config 1 so `last_goal_meeting_completed_at` is now.
    let start1 = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/start",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({ "config_id": cfg_empty.id }))
        .send()
        .await?;
    assert_eq!(start1.status(), StatusCode::CREATED);
    let m1: Value = start1.json().await?;
    let m1_id = m1["id"].as_str().expect("meeting 1 id").to_string();
    srv.store
        .finalize_goal_meeting(
            &m1_id,
            GoalMeetingRecap {
                summary: "Planned wave 1.".into(),
                ..Default::default()
            },
            None,
        )
        .await?;

    assert!(
        srv.store
            .last_goal_meeting_completed_at(&goal.id)
            .await?
            .is_some()
    );

    // Periodic sweep must skip Config 2 (`Interval` 60m -> 30m cooldown) because Config 1 just completed.
    run_meetings_sweep_once(&srv.state).await;
    let meetings_after_sweep = srv.store.list_goal_meetings(&goal.id, 10).await?;
    assert_eq!(
        meetings_after_sweep.len(),
        1,
        "scheduled interval config must NOT fire back-to-back within cross-meeting cooldown"
    );

    // Operator manual start for Config 2 MUST still run immediately despite the cooldown.
    let manual_start = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/start",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({ "config_id": cfg_interval.id }))
        .send()
        .await?;
    assert_eq!(manual_start.status(), StatusCode::CREATED);
    let meetings_after_manual = srv.store.list_goal_meetings(&goal.id, 10).await?;
    assert_eq!(meetings_after_manual.len(), 2);
    Ok(())
}

#[tokio::test]
async fn steering_focus_injected_into_meeting_discussion_scribe_and_plan_prompts_and_emits_meeting_completed()
-> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("focus").await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "focus".into(),
            title: "Optimize audio capture".into(),
            statement: "Keep capture glitch-free under load".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "audio-step".into(),
                text: "Verify audio glitch-free on hardware".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(30),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;

    // Set steering_focus via PATCH /api/goals/{id} (including an @all token to verify defanging).
    let patch_resp = srv
        .client
        .patch(format!("{}/api/goals/{}", srv.base_url, goal.id))
        .bearer_auth(&admin)
        .json(&json!({
            "steering_focus": "Prioritize iOS ring-buffer underruns @all before UI polish"
        }))
        .send()
        .await?;
    assert_eq!(patch_resp.status(), StatusCode::OK);

    // 1. Trigger a solo `goal-plan:` turn and verify steering_focus + needs_human/checklist_item_id guidance.
    let plan_resp = srv
        .client
        .post(format!("{}/api/goals/{}/plan", srv.base_url, goal.id))
        .bearer_auth(&admin)
        .send()
        .await?;
    assert_eq!(plan_resp.status(), StatusCode::OK);
    let plan_body: Value = plan_resp.json().await?;
    assert_eq!(plan_body["triggered"], true);
    let plan_seq = plan_body["message_seq"].as_i64().expect("plan message_seq");
    let tracking_tid = goal.thread_id.clone().expect("tracking thread");
    let tracking_msgs = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("focus".into()),
            channel: Some(thread_channel(&tracking_tid)),
            ..Default::default()
        })
        .await?;
    let plan_msg = tracking_msgs
        .iter()
        .find(|m| m.seq == plan_seq)
        .expect("plan message");
    assert!(
        plan_msg
            .body
            .contains("**Current Goal Focus (operator directive):**")
    );
    assert!(
        plan_msg
            .body
            .contains("Prioritize iOS ring-buffer underruns")
    );
    assert!(
        !plan_msg.body.contains("@all"),
        "steering_focus must defang @mentions"
    );
    assert!(plan_msg.body.contains("needs_human: true"));
    assert!(plan_msg.body.contains("checklist_item_id"));

    // 2. Start a 2-round meeting and verify steering_focus appears in Round 1, Round 2, and Scribe Commit,
    //    and finalizing emits `HubEvent::GoalEvent { event_kind: "meeting_completed" }`.
    let mut events_rx = srv.store.subscribe();
    let start_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/start",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({
            "title": "Audio Strategy Sync",
            "participants": [
                { "agent_id": "lead-a", "role": "lead" },
                { "agent_id": "critic-b", "role": "critic" }
            ],
            "scribe_agent_id": "lead-a",
            "discussion_rounds": 2,
            "max_turns": 6,
            "allow_actions": true
        }))
        .send()
        .await?;
    assert_eq!(start_resp.status(), StatusCode::CREATED);
    let mtg: Value = start_resp.json().await?;
    let mtg_id = mtg["id"].as_str().expect("mtg id").to_string();
    let transcript_tid = mtg["transcript_thread_id"]
        .as_str()
        .expect("transcript_thread_id")
        .to_string();

    let r1s0 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mtg_id}:r1:s0"
        ))
        .await?;
    assert!(
        r1s0.body
            .contains("**Current Goal Focus (operator directive):**")
    );
    assert!(r1s0.body.contains("Prioritize iOS ring-buffer underruns"));
    assert!(!r1s0.body.contains("@all"));
    srv.simulate_agent_turn(
        "focus",
        &transcript_tid,
        "lead-a",
        r1s0.seq,
        "Fix ring buffer.",
    )
    .await?;

    let r1s1 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mtg_id}:r1:s1"
        ))
        .await?;
    assert!(
        r1s1.body
            .contains("**Current Goal Focus (operator directive):**")
    );
    assert!(r1s1.body.contains("Prioritize iOS ring-buffer underruns"));
    srv.simulate_agent_turn(
        "focus",
        &transcript_tid,
        "critic-b",
        r1s1.seq,
        "Add underrun test.",
    )
    .await?;

    let r2s0 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mtg_id}:r2:s0"
        ))
        .await?;
    assert!(
        r2s0.body
            .contains("**Current Goal Focus (operator directive):**")
    );
    assert!(r2s0.body.contains("Prioritize iOS ring-buffer underruns"));
    srv.simulate_agent_turn(
        "focus",
        &transcript_tid,
        "lead-a",
        r2s0.seq,
        "Aligned [CONVERGED]",
    )
    .await?;

    let r2s1 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mtg_id}:r2:s1"
        ))
        .await?;
    assert!(
        r2s1.body
            .contains("**Current Goal Focus (operator directive):**")
    );
    srv.simulate_agent_turn(
        "focus",
        &transcript_tid,
        "critic-b",
        r2s1.seq,
        "Agreed [CONVERGED]",
    )
    .await?;

    let commit_prompt = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX}{mtg_id}"
        ))
        .await?;
    assert!(
        commit_prompt
            .body
            .contains("**Current Goal Focus (operator directive):**")
    );
    assert!(
        commit_prompt
            .body
            .contains("Prioritize iOS ring-buffer underruns")
    );
    assert!(commit_prompt.body.contains("needs_human: true"));
    assert!(commit_prompt.body.contains("checklist_item_id"));

    srv.simulate_agent_turn(
        "focus",
        &transcript_tid,
        "lead-a",
        commit_prompt.seq,
        "Summary:\nCommitted ring-buffer tasks.",
    )
    .await?;

    let mut saw_meeting_completed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(HubEvent::GoalEvent {
            project_slug,
            goal_id,
            event_kind,
            payload,
        })) = tokio::time::timeout(Duration::from_millis(100), events_rx.recv()).await
            && event_kind == "meeting_completed"
            && goal_id == goal.id
        {
            assert_eq!(project_slug, "focus");
            assert_eq!(payload["meeting_id"], mtg_id);
            saw_meeting_completed = true;
            break;
        }
    }
    ensure!(
        saw_meeting_completed,
        "finalizing a goal meeting must emit HubEvent::GoalEvent(meeting_completed)"
    );
    Ok(())
}

#[tokio::test]
async fn pr_merge_on_checklist_goal_promotes_unblocked_backlog_and_posts_deduped_step_check_prompt()
-> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("signoff-merge").await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "signoff-merge".into(),
            title: "Ship qualitative polish".into(),
            statement: "Complete every qualitative check".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![
                GoalChecklistItem {
                    id: "step-open".into(),
                    text: "Verify dark theme contrast".into(),
                    done: false,
                    proof: None,
                },
                GoalChecklistItem {
                    id: "step-done".into(),
                    text: "Bootstrap palette tokens".into(),
                    done: true,
                    proof: Some("already done".into()),
                },
            ],
            daily_turn_budget: Some(25),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;

    let parent_task = srv
        .store
        .create_item(CreateItem {
            project_slug: "signoff-merge".into(),
            external_id: None,
            title: "Implement dark contrast tokens".into(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::InProgress),
            priority: Priority::P1,
            description: String::new(),
            author_id: "critic-b".into(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;
    srv.store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: parent_task.id.clone(),
            checklist_item_id: None,
            created_by: "operator".into(),
        })
        .await?;

    let other_open_blocker = srv
        .store
        .create_item(CreateItem {
            project_slug: "signoff-merge".into(),
            external_id: None,
            title: "Unfinished sibling prerequisite".into(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::InProgress),
            priority: Priority::P2,
            description: String::new(),
            author_id: "lead-a".into(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;

    let make_backlog_dep = |title: &str, blocked_by: Vec<String>, needs_human: bool| CreateItem {
        project_slug: "signoff-merge".into(),
        external_id: None,
        title: title.into(),
        kind: ItemKind::Task,
        status: Some(ItemStatus::Backlog),
        priority: Priority::P1,
        description: String::new(),
        author_id: "lead-a".into(),
        author_model: None,
        pr_number: None,
        pr_url: None,
        branch: None,
        head_sha: None,
        checks_status: None,
        is_draft: false,
        is_fork: false,
        parent_id: None,
        blocked_by,
        acceptance_criteria: Vec::new(),
        external_readonly: false,
        needs_human,
        milestone_id: None,
        from_github_sync: false,
        allow_checks_event: false,
    };

    let dep_promotable = srv
        .store
        .create_item(make_backlog_dep(
            "Follow-up contrast audit",
            vec![parent_task.id.clone()],
            false,
        ))
        .await?;
    let dep_human = srv
        .store
        .create_item(make_backlog_dep(
            "Physical OLED display check",
            vec![parent_task.id.clone()],
            true,
        ))
        .await?;
    let dep_still_blocked = srv
        .store
        .create_item(make_backlog_dep(
            "Needs both prereqs",
            vec![parent_task.id.clone(), other_open_blocker.id.clone()],
            false,
        ))
        .await?;
    let dep_archived = srv
        .store
        .create_item(make_backlog_dep(
            "Archived obsolete follow-up",
            vec![parent_task.id.clone()],
            false,
        ))
        .await?;
    srv.store
        .update_item(
            &dep_archived.id,
            UpdateItem {
                archived: Some(true),
                ..Default::default()
            },
        )
        .await?;

    let pr_item = srv
        .store
        .create_item(CreateItem {
            project_slug: "signoff-merge".into(),
            external_id: None,
            title: "Apply AA+ dark contrast tokens".into(),
            kind: ItemKind::Pr,
            status: Some(ItemStatus::InReview),
            priority: Priority::P1,
            description: String::new(),
            author_id: "critic-b".into(),
            author_model: None,
            pr_number: Some(77),
            pr_url: None,
            branch: Some("bridge/critic-b/contrast".into()),
            head_sha: Some("2222222222222222222222222222222222222222".into()),
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: Some(parent_task.id.clone()),
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;

    let mut events_rx = srv.store.subscribe();

    // Merge PR #77!
    srv.store
        .update_item(
            &pr_item.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await?;

    // 1. Verify `goal-step-check:` prompt lands in the goal's tracking thread mentioning `critic-b`.
    let step_check_ref = format!(
        "{GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX}{}:{}",
        goal.id, pr_item.id
    );
    let step_check_msg = srv.wait_for_external_ref(&step_check_ref).await?;
    assert_eq!(step_check_msg.mentions, vec!["critic-b"]);
    assert!(step_check_msg.body.contains("PR #77"));
    assert!(step_check_msg.body.contains("step-open"));
    assert!(step_check_msg.body.contains("Verify dark theme contrast"));
    assert!(
        !step_check_msg.body.contains("step-done"),
        "already completed checklist steps should not be listed as remaining"
    );
    assert!(step_check_msg.body.contains("checklist_item_id"));
    assert!(step_check_msg.body.contains("bridge_goal_step_submit"));

    // 2. Verify unblocked eligible backlog dependent promoted to `ready`; human/blocked/archived stay `backlog`.
    let mut promoted = false;
    for _ in 0..80 {
        if let Some(updated) = srv.store.get_item(&dep_promotable.id).await?
            && updated.status == ItemStatus::Ready
        {
            promoted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    ensure!(
        promoted,
        "unblocked backlog dependent must be promoted to ready on linked PR merge"
    );
    assert_eq!(
        srv.store
            .get_item(&dep_human.id)
            .await?
            .expect("dep_human")
            .status,
        ItemStatus::Backlog
    );
    assert_eq!(
        srv.store
            .get_item(&dep_still_blocked.id)
            .await?
            .expect("dep_still_blocked")
            .status,
        ItemStatus::Backlog
    );
    assert_eq!(
        srv.store
            .get_item(&dep_archived.id)
            .await?
            .expect("dep_archived")
            .status,
        ItemStatus::Backlog
    );

    // 3. Verify `HubEvent::GoalEvent(pr_merged)` was emitted EXACTLY ONCE (for `pr_item.id` only,
    //    never duplicated when `parent_task` auto-completes to Merged).
    let mut pr_merged_events: Vec<Value> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(600);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(80), events_rx.recv()).await {
            Ok(Ok(HubEvent::GoalEvent {
                project_slug,
                goal_id,
                event_kind,
                payload,
            })) if event_kind == "pr_merged" && goal_id == goal.id => {
                assert_eq!(project_slug, "signoff-merge");
                pr_merged_events.push(payload);
            }
            Ok(Ok(_) | Err(_)) | Err(_) => {}
        }
    }
    assert_eq!(
        pr_merged_events.len(),
        1,
        "parent auto-completion must not emit a second pr_merged GoalEvent: {pr_merged_events:?}"
    );
    assert_eq!(pr_merged_events[0]["item_id"], pr_item.id);
    assert_eq!(pr_merged_events[0]["pr_number"], 77);

    // 4. Re-updating the already-merged PR must NOT post a duplicate `goal-step-check:` message,
    //    and auto-completing `parent_task` must NOT post a second `goal-step-check:` for the parent.
    srv.store
        .update_item(
            &pr_item.id,
            UpdateItem {
                description: Some("post-merge note".into()),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let tid = goal.thread_id.clone().expect("goal thread");
    let msgs = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("signoff-merge".into()),
            channel: Some(thread_channel(&tid)),
            ..Default::default()
        })
        .await?;
    let all_step_check_refs: Vec<&str> = msgs
        .iter()
        .filter_map(|m| m.external_ref.as_deref())
        .filter(|r| r.starts_with(GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX))
        .collect();
    assert_eq!(
        all_step_check_refs,
        vec![step_check_ref.as_str()],
        "step-check prompt must be emitted once for the PR only (never duplicated for parent task)"
    );
    Ok(())
}

#[tokio::test]
async fn pr_merge_does_not_promote_backlog_dependent_until_parent_task_completes() -> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("multi-pr-parent").await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "multi-pr-parent".into(),
            title: "Ship two-part refactor".into(),
            statement: "Complete both child PRs before starting follow-up wave".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "step-1".into(),
                text: "Both PRs merged cleanly".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(25),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;

    let parent_task = srv
        .store
        .create_item(CreateItem {
            project_slug: "multi-pr-parent".into(),
            external_id: None,
            title: "Two-PR parent feature".into(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::InProgress),
            priority: Priority::P1,
            description: String::new(),
            author_id: "lead-a".into(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;
    srv.store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: parent_task.id.clone(),
            checklist_item_id: None,
            created_by: "operator".into(),
        })
        .await?;

    let make_child_pr = |title: &str, pr_num: u64, sha: &str| CreateItem {
        project_slug: "multi-pr-parent".into(),
        external_id: None,
        title: title.into(),
        kind: ItemKind::Pr,
        status: Some(ItemStatus::InReview),
        priority: Priority::P1,
        description: String::new(),
        author_id: "lead-a".into(),
        author_model: None,
        pr_number: Some(pr_num),
        pr_url: None,
        branch: Some(format!("bridge/lead-a/pr-{pr_num}")),
        head_sha: Some(sha.into()),
        checks_status: None,
        is_draft: false,
        is_fork: false,
        parent_id: Some(parent_task.id.clone()),
        blocked_by: Vec::new(),
        acceptance_criteria: Vec::new(),
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        from_github_sync: false,
        allow_checks_event: false,
    };

    let pr1 = srv
        .store
        .create_item(make_child_pr(
            "Part 1 PR",
            101,
            "1111111111111111111111111111111111111111",
        ))
        .await?;
    let pr2 = srv
        .store
        .create_item(make_child_pr(
            "Part 2 PR",
            102,
            "2222222222222222222222222222222222222222",
        ))
        .await?;

    let dependent = srv
        .store
        .create_item(CreateItem {
            project_slug: "multi-pr-parent".into(),
            external_id: None,
            title: "Wave 2 dependent task".into(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Backlog),
            priority: Priority::P1,
            description: String::new(),
            author_id: "lead-a".into(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: vec![parent_task.id.clone()],
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;

    // Merge PR #1 while PR #2 is still open -> parent stays InProgress, dependent MUST stay Backlog.
    srv.store
        .update_item(
            &pr1.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(250)).await;

    assert_eq!(
        srv.store
            .get_item(&parent_task.id)
            .await?
            .expect("parent_task")
            .status,
        ItemStatus::InProgress,
        "parent with remaining open sibling PR must stay in_progress"
    );
    assert_eq!(
        srv.store
            .get_item(&dependent.id)
            .await?
            .expect("dependent")
            .status,
        ItemStatus::Backlog,
        "backlog dependent must NOT promote while parent task is still open"
    );

    // Merge PR #2 -> parent auto-completes to Merged and dependent promotes to Ready.
    srv.store
        .update_item(
            &pr2.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await?;

    let mut promoted = false;
    for _ in 0..80 {
        if let Some(updated) = srv.store.get_item(&dependent.id).await?
            && updated.status == ItemStatus::Ready
        {
            promoted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    ensure!(
        promoted,
        "backlog dependent must promote to ready once final child PR completes parent task"
    );
    assert_eq!(
        srv.store
            .get_item(&parent_task.id)
            .await?
            .expect("parent_task")
            .status,
        ItemStatus::Merged
    );
    Ok(())
}

#[tokio::test]
async fn mcp_finalize_and_scribe_turn_emit_single_meeting_completed_including_locked_thread()
-> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("mtg-once").await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "mtg-once".into(),
            title: "Deterministic meeting completion events".into(),
            statement: "Ensure meeting_completed emits exactly once in all finalize paths".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "step-1".into(),
                text: "Verify single event".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(30),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;

    // Part 1: Scribe calls MCP `finalize_goal_meeting` right before its turn completes.
    let start_resp = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/start",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({
            "title": "Race Guard Sync",
            "participants": [
                { "agent_id": "lead-a", "role": "lead" },
                { "agent_id": "critic-b", "role": "critic" }
            ],
            "scribe_agent_id": "lead-a",
            "discussion_rounds": 1,
            "max_turns": 4,
            "allow_actions": true
        }))
        .send()
        .await?;
    assert_eq!(start_resp.status(), StatusCode::CREATED);
    let mtg1: Value = start_resp.json().await?;
    let mtg1_id = mtg1["id"].as_str().expect("mtg1 id").to_string();
    let transcript1 = mtg1["transcript_thread_id"]
        .as_str()
        .expect("transcript1")
        .to_string();

    let r1s0 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mtg1_id}:r1:s0"
        ))
        .await?;
    srv.simulate_agent_turn("mtg-once", &transcript1, "lead-a", r1s0.seq, "Plan A")
        .await?;
    let r1s1 = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{mtg1_id}:r1:s1"
        ))
        .await?;
    srv.simulate_agent_turn("mtg-once", &transcript1, "critic-b", r1s1.seq, "Agreed")
        .await?;
    let commit_prompt = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX}{mtg1_id}"
        ))
        .await?;

    let mut events_rx = srv.store.subscribe();

    // Scribe finalizes via MCP path (`recap_message_seq = None`) before turn ends.
    srv.store
        .finalize_goal_meeting(
            &mtg1_id,
            GoalMeetingRecap {
                summary: "Committed via MCP tool.".into(),
                decisions: vec!["Ship atomic event".into()],
                ..Default::default()
            },
            None,
        )
        .await?;

    // Wait for GoalUpdated handler to post the recap card.
    let _recap_msg = srv
        .wait_for_external_ref(&format!(
            "{GOAL_MEETING_RECAP_EXTERNAL_REF_PREFIX}{mtg1_id}"
        ))
        .await?;

    // Now the Scribe's dispatch turn finishes, invoking `finalize_after_scribe_turn`.
    srv.simulate_agent_turn(
        "mtg-once",
        &transcript1,
        "lead-a",
        commit_prompt.seq,
        "Finalized via MCP.",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(250)).await;

    let mut mtg1_completed_events = 0usize;
    while let Ok(ev) = events_rx.try_recv() {
        if let HubEvent::GoalEvent {
            goal_id,
            event_kind,
            payload,
            ..
        } = ev
            && goal_id == goal.id
            && event_kind == "meeting_completed"
            && payload["meeting_id"] == mtg1_id
        {
            mtg1_completed_events += 1;
        }
    }
    assert_eq!(
        mtg1_completed_events, 1,
        "MCP finalize + scribe turn completion must emit meeting_completed exactly once"
    );

    // Part 2: Tracking thread is locked -> MCP finalize must STILL emit meeting_completed once.
    let start_resp2 = srv
        .client
        .post(format!(
            "{}/api/goals/{}/meetings/start",
            srv.base_url, goal.id
        ))
        .bearer_auth(&admin)
        .json(&json!({
            "title": "Locked Thread Sync",
            "participants": [
                { "agent_id": "lead-a", "role": "lead" }
            ],
            "scribe_agent_id": "lead-a",
            "discussion_rounds": 1,
            "max_turns": 3,
            "allow_actions": true
        }))
        .send()
        .await?;
    assert_eq!(start_resp2.status(), StatusCode::CREATED);
    let mtg2: Value = start_resp2.json().await?;
    let mtg2_id = mtg2["id"].as_str().expect("mtg2 id").to_string();

    let tracking_tid = goal.thread_id.clone().expect("tracking thread id");
    srv.store
        .update_thread(
            &tracking_tid,
            UpdateThread {
                locked: Some(true),
                ..Default::default()
            },
        )
        .await?;

    let mut locked_events_rx = srv.store.subscribe();
    srv.store
        .finalize_goal_meeting(
            &mtg2_id,
            GoalMeetingRecap {
                summary: "Finalized while tracking thread locked.".into(),
                ..Default::default()
            },
            None,
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(250)).await;

    let mut mtg2_completed_events = 0usize;
    while let Ok(ev) = locked_events_rx.try_recv() {
        if let HubEvent::GoalEvent {
            goal_id,
            event_kind,
            payload,
            ..
        } = ev
            && goal_id == goal.id
            && event_kind == "meeting_completed"
            && payload["meeting_id"] == mtg2_id
        {
            mtg2_completed_events += 1;
        }
    }
    assert_eq!(
        mtg2_completed_events, 1,
        "MCP finalize must still emit meeting_completed once when tracking thread is locked"
    );
    assert!(
        srv.store
            .message_by_external_ref(&format!(
                "{GOAL_MEETING_RECAP_EXTERNAL_REF_PREFIX}{mtg2_id}"
            ))
            .await?
            .is_none(),
        "locked tracking thread must not receive a recap card"
    );
    Ok(())
}

#[tokio::test]
async fn items_rest_api_persists_needs_human_on_create_and_patch() -> Result<()> {
    let srv = MeetingsTestServer::spawn().await?;
    srv.setup_project_and_agents("human-gate").await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;

    // 1. POST /api/items with needs_human: true persists true.
    let create_human = srv
        .client
        .post(format!("{}/api/items", srv.base_url))
        .bearer_auth(&admin)
        .json(&json!({
            "project_slug": "human-gate",
            "title": "Verify Bluetooth audio on physical phone",
            "kind": "task",
            "status": "ready",
            "needs_human": true
        }))
        .send()
        .await?;
    assert_eq!(create_human.status(), StatusCode::CREATED);
    let created: Value = create_human.json().await?;
    let item_id = created["id"].as_str().expect("item id").to_string();
    assert_eq!(created["needs_human"], true);

    // Confirm via GET /api/items/{id}.
    let fetched: Value = srv
        .client
        .get(format!("{}/api/items/{item_id}", srv.base_url))
        .bearer_auth(&admin)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(fetched["needs_human"], true);

    // 2. PATCH /api/items/{id} toggles needs_human to false, then back to true.
    let clear_resp = srv
        .client
        .patch(format!("{}/api/items/{item_id}", srv.base_url))
        .bearer_auth(&admin)
        .json(&json!({ "needs_human": false }))
        .send()
        .await?;
    assert_eq!(clear_resp.status(), StatusCode::OK);
    let cleared: Value = clear_resp.json().await?;
    assert_eq!(cleared["needs_human"], false);

    let set_resp = srv
        .client
        .patch(format!("{}/api/items/{item_id}", srv.base_url))
        .bearer_auth(&admin)
        .json(&json!({ "needs_human": true }))
        .send()
        .await?;
    assert_eq!(set_resp.status(), StatusCode::OK);
    let re_set: Value = set_resp.json().await?;
    assert_eq!(re_set["needs_human"], true);

    // 3. Omitting needs_human on POST /api/items defaults to false.
    let create_default = srv
        .client
        .post(format!("{}/api/items", srv.base_url))
        .bearer_auth(&admin)
        .json(&json!({
            "project_slug": "human-gate",
            "title": "Automated unit test task",
            "kind": "task"
        }))
        .send()
        .await?;
    assert_eq!(create_default.status(), StatusCode::CREATED);
    let default_item: Value = create_default.json().await?;
    assert_eq!(default_item["needs_human"], false);
    Ok(())
}
