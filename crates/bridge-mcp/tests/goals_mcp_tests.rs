//! Integration tests for Goal Autonomy MCP tools, dispatched permission profiles,
//! checklist step sign-off submissions, experiment-to-memory auto-capture, meeting finalization,
//! enriched `bridge_goal_get`, `bridge_goal_link` `checklist_item_id`, and member scoping.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bridge_core::{
    AdvanceGoalMeeting, AgentRole, ApprovalKind, ApprovalState, BridgeResult, BridgeStore,
    CreateAttachment, CreateGoal, CreateGoalMeeting, CreateItem, DISPATCHED_PROFILE_HEADER,
    DISPATCHED_SESSION_HEADER, GOAL_STEP_SIGNOFF_ACTION_KIND, GOAL_STEP_SIGNOFF_APPROVE_OPTION,
    GoalChecklistItem, GoalDirection, GoalKind, GoalMeetingPostMode, GoalMeetingRecap,
    GoalMeetingScheduleKind, GoalMeetingStatus, GoalMeetingTriggerKind, GoalStatus, ItemKind,
    MAX_MEMORY_TITLE_CHARS, MemberRole, MemoryFilter, MemoryLink, MemoryLinkRel, MemoryRecallMode,
    Priority, UpsertGoalMeetingConfig, UpsertProject,
};
use bridge_mcp::{
    BridgeHooks, McpCaller, McpState, MemberScope, access::tool_access, authorize_held_turn,
};
use bridge_store::SqliteStore;
use common::{call_tool, make_caller, spawn_mcp_server};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};

#[derive(Default)]
struct MemoryMutationHooks {
    mutated: Mutex<Vec<(String, String, bool)>>,
}

#[async_trait]
impl BridgeHooks for MemoryMutationHooks {
    async fn sync_github(&self, _project: &str, _pr: Option<Vec<u64>>) -> BridgeResult<Value> {
        Ok(json!({ "synced": false }))
    }

    async fn post_github_review(
        &self,
        _item: &bridge_core::WorkItem,
        _review: &bridge_core::ReviewRecord,
    ) -> BridgeResult<Option<String>> {
        Ok(None)
    }

    async fn on_memory_mutated(&self, project: &str, memory_id: &str, deleted: bool) {
        self.mutated
            .lock()
            .unwrap()
            .push((project.to_string(), memory_id.to_string(), deleted));
    }
}

async fn sqlite_store_with_projects(slugs: &[&str]) -> Arc<SqliteStore> {
    let store = Arc::new(SqliteStore::open_in_memory().expect("open sqlite db"));
    for slug in slugs {
        store
            .upsert_project(UpsertProject {
                slug: (*slug).to_string(),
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
    }
    store
}

fn dispatched_client(profile: &str) -> reqwest::Client {
    let mut headers = HeaderMap::new();
    headers.insert(DISPATCHED_SESSION_HEADER, HeaderValue::from_static("1"));
    headers.insert(
        DISPATCHED_PROFILE_HEADER,
        HeaderValue::from_str(profile).unwrap(),
    );
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap()
}

async fn seed_checklist_goal(store: &SqliteStore, project_slug: &str) -> bridge_core::Goal {
    store
        .create_goal(CreateGoal {
            project_slug: project_slug.to_string(),
            title: "Ship autonomous release pipeline".to_string(),
            statement: "Complete every verification step cleanly.".to_string(),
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
                    id: "chk-1".to_string(),
                    text: "Run end-to-end smoke suite".to_string(),
                    done: false,
                    proof: None,
                },
                GoalChecklistItem {
                    id: "chk-2".to_string(),
                    text: "Publish release notes".to_string(),
                    done: false,
                    proof: None,
                },
            ],
            daily_turn_budget: Some(25),
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "hub-owner".to_string(),
        })
        .await
        .expect("create checklist goal")
}

async fn seed_numeric_goal(store: &SqliteStore, project_slug: &str) -> bridge_core::Goal {
    store
        .create_goal(CreateGoal {
            project_slug: project_slug.to_string(),
            title: "Cut query p95 latency".to_string(),
            statement: "Reduce p95 query latency from 420ms to 40ms.".to_string(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: Some("p95 latency".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".to_string()),
            baseline_value: Some(420.0),
            target_value: Some(40.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(25),
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "hub-owner".to_string(),
        })
        .await
        .expect("create numeric goal")
}

async fn seed_meeting(
    store: &SqliteStore,
    goal_id: &str,
    trigger_ref: &str,
    status: GoalMeetingStatus,
) -> bridge_core::GoalMeeting {
    let meeting = store
        .create_goal_meeting(CreateGoalMeeting {
            goal_id: goal_id.to_string(),
            config_id: None,
            title: "Crew Strategy Sync".to_string(),
            trigger_kind: GoalMeetingTriggerKind::Manual,
            trigger_ref: trigger_ref.to_string(),
            post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
            transcript_thread_id: None,
            participants: Vec::new(),
            scribe_agent_id: Some("agent-alpha".to_string()),
            agenda_prompt: "Align on next wave.".to_string(),
            allow_actions: true,
            discussion_rounds: 2,
            max_turns: 8,
            skip_if_active: false,
        })
        .await
        .expect("create meeting")
        .expect("meeting inserted");

    match status {
        GoalMeetingStatus::Discussing => meeting,
        GoalMeetingStatus::Committing => store
            .advance_goal_meeting(
                &meeting.id,
                AdvanceGoalMeeting {
                    status: Some(GoalMeetingStatus::Committing),
                    ..Default::default()
                },
            )
            .await
            .expect("advance to committing"),
        GoalMeetingStatus::Cancelled => store
            .cancel_goal_meeting(&meeting.id, Some("operator cancelled"))
            .await
            .expect("cancel meeting"),
        GoalMeetingStatus::Completed => store
            .finalize_goal_meeting(
                &meeting.id,
                GoalMeetingRecap {
                    summary: "Prior recap".to_string(),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("finalize meeting"),
        GoalMeetingStatus::Failed => store
            .advance_goal_meeting(
                &meeting.id,
                AdvanceGoalMeeting {
                    status: Some(GoalMeetingStatus::Failed),
                    error: Some("timed out".to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("fail meeting"),
    }
}

async fn seed_task_item(store: &SqliteStore, project_slug: &str, title: &str) -> String {
    store
        .create_item(CreateItem {
            project_slug: project_slug.to_string(),
            external_id: None,
            title: title.to_string(),
            kind: ItemKind::Task,
            status: None,
            priority: Priority::P1,
            description: String::new(),
            author_id: "agent-alpha".to_string(),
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
        .await
        .expect("create task item")
        .id
}

async fn seed_attachment(store: &SqliteStore, project_slug: &str, filename: &str) -> String {
    store
        .create_attachment(CreateAttachment {
            project_slug: project_slug.to_string(),
            uploader_id: "agent-alpha".to_string(),
            filename: filename.to_string(),
            content_type: "text/plain".to_string(),
            data: b"proof artifact".to_vec(),
        })
        .await
        .expect("create attachment")
        .id
}

#[tokio::test]
async fn dispatched_session_goal_tool_permission_gates() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let goal = seed_checklist_goal(&store, "alpha").await;
    let meeting = seed_meeting(
        &store,
        &goal.id,
        "perm-check-1",
        GoalMeetingStatus::Committing,
    )
    .await;

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("agent-alpha", AgentRole::Agent)))
            .await
            .unwrap();
    let base = format!("http://{addr}");

    let read_only_dispatched = dispatched_client("read_review_reply");
    let worktree_dispatched = dispatched_client("worktree_edit");

    // 1. bridge_goal_experiment_list is allowed in ReadReviewReply discussion rounds.
    let (is_err, list_res) = call_tool(
        &read_only_dispatched,
        &base,
        "bridge_goal_experiment_list",
        json!({ "goal_id": goal.id }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "experiment_list must be allowed in ReadReviewReply: {list_res}"
    );
    assert_eq!(list_res["goal_id"], goal.id);
    assert_eq!(list_res["experiments"], json!([]));

    // 2. All 3 new mutating goal tools are blocked in ReadReviewReply.
    for (tool, args) in [
        (
            "bridge_goal_step_submit",
            json!({
                "goal_id": goal.id,
                "checklist_item_id": "chk-1",
                "summary": "Smoke suite passed"
            }),
        ),
        (
            "bridge_goal_experiment_upsert",
            json!({
                "goal_id": goal.id,
                "title": "Test batching",
                "hypothesis": "Batching reduces overhead"
            }),
        ),
        (
            "bridge_goal_meeting_finalize",
            json!({
                "meeting_id": meeting.id,
                "summary": "Aligned on milestones"
            }),
        ),
    ] {
        let (is_err, body) = call_tool(&read_only_dispatched, &base, tool, args)
            .await
            .unwrap();
        assert!(is_err, "{tool} must be rejected in ReadReviewReply");
        assert_eq!(body["code"], "forbidden");
        assert!(
            body.to_string().contains("only reads and replies"),
            "{tool}: {body}"
        );
    }

    // 3. All 3 mutating goal tools + read tool succeed in WorktreeEdit.
    let (is_err, step_res) = call_tool(
        &worktree_dispatched,
        &base,
        "bridge_goal_step_submit",
        json!({
            "goal_id": goal.id,
            "checklist_item_id": "chk-1",
            "summary": "Smoke suite passed in worktree"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "step_submit failed in WorktreeEdit: {step_res}");
    assert!(step_res["approval_id"].as_str().is_some());

    let (is_err, exp_res) = call_tool(
        &worktree_dispatched,
        &base,
        "bridge_goal_experiment_upsert",
        json!({
            "goal_id": goal.id,
            "title": "Test batching",
            "hypothesis": "Batching reduces overhead"
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "experiment_upsert failed in WorktreeEdit: {exp_res}"
    );

    let (is_err, list_after) = call_tool(
        &read_only_dispatched,
        &base,
        "bridge_goal_experiment_list",
        json!({ "goal_id": goal.id }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(list_after["experiments"].as_array().unwrap().len(), 1);

    let (is_err, fin_res) = call_tool(
        &worktree_dispatched,
        &base,
        "bridge_goal_meeting_finalize",
        json!({
            "meeting_id": meeting.id,
            "summary": "Committed milestone and initial tasks"
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "meeting_finalize failed in WorktreeEdit: {fin_res}"
    );
    assert_eq!(fin_res["meeting"]["status"], "completed");
}

#[tokio::test]
async fn goal_step_submit_creates_deduplicated_signoff_decision_card() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let goal = seed_checklist_goal(&store, "alpha").await;
    let numeric_goal = seed_numeric_goal(&store, "alpha").await;
    let item_id = seed_task_item(&store, "alpha", "Verify smoke runner").await;
    let attachment_id = seed_attachment(&store, "alpha", "smoke-log.txt").await;

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("agent-alpha", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, first) = call_tool(
        &client,
        &base,
        "bridge_goal_step_submit",
        json!({
            "goal_id": goal.id,
            "checklist_item_id": "chk-1",
            "summary": "All 14 smoke checks passed cleanly.",
            "proof": "commit deadbeef + smoke-log.txt",
            "attachment_ids": [attachment_id],
            "item_ids": [item_id]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "first submit failed: {first}");
    let approval_id = first["approval_id"]
        .as_str()
        .expect("approval_id")
        .to_string();
    let sub_id = first["submission"]["id"]
        .as_str()
        .expect("submission.id")
        .to_string();
    assert_eq!(first["submission"]["status"], "pending_review");
    assert_eq!(first["submission"]["submitted_by"], "agent-alpha");
    assert_eq!(first["submission"]["approval_id"], approval_id);

    // Inspect the backing Decision card in SQLite.
    let approval = store
        .get_approval(&approval_id)
        .await
        .unwrap()
        .expect("decision card exists");
    assert_eq!(approval.kind, ApprovalKind::Decision);
    assert_eq!(approval.action_kind, GOAL_STEP_SIGNOFF_ACTION_KIND);
    assert_eq!(approval.state, ApprovalState::Pending);
    assert!(
        approval
            .options
            .iter()
            .any(|opt| opt == GOAL_STEP_SIGNOFF_APPROVE_OPTION)
    );

    // Re-submitting the same open checklist item deduplicates to the exact same card & submission.
    let (is_err, second) = call_tool(
        &client,
        &base,
        "bridge_goal_step_submit",
        json!({
            "goal_id": goal.id,
            "checklist_item_id": "chk-1",
            "summary": "Re-submitting while pending."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "dedup submit failed: {second}");
    assert_eq!(second["approval_id"], approval_id);
    assert_eq!(second["submission"]["id"], sub_id);

    // Numeric goals reject step sign-off submissions cleanly.
    let (is_err, bad) = call_tool(
        &client,
        &base,
        "bridge_goal_step_submit",
        json!({
            "goal_id": numeric_goal.id,
            "checklist_item_id": "chk-1",
            "summary": "Not a checklist goal"
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(bad["code"], "invalid_input");
}

#[tokio::test]
async fn goal_experiment_upsert_auto_captures_ambient_memories_idempotently() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let hooks = Arc::new(MemoryMutationHooks::default());
    let goal = seed_numeric_goal(&store, "alpha").await;

    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("agent-alpha", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Proposed experiment does not create a memory.
    let (is_err, proposed) = call_tool(
        &client,
        &base,
        "bridge_goal_experiment_upsert",
        json!({
            "goal_id": goal.id,
            "title": "Unbounded in-memory query cache",
            "hypothesis": "Caching raw rows cuts p95 by 50%.",
            "status": "proposed",
            "branch": "exp/query-cache",
            "baseline_value": 420.0
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "proposed upsert failed: {proposed}");
    let exp1_id = proposed["experiment"]["id"].as_str().unwrap().to_string();
    assert!(proposed["memory_id"].is_null());
    assert!(proposed["memory"].is_null());
    assert_eq!(
        store
            .list_memories(MemoryFilter {
                project_slug: Some("alpha".to_string()),
                ..Default::default()
            })
            .await
            .unwrap()
            .len(),
        0
    );

    // 2. Updating to `discarded` with `outcome_notes` auto-captures an Ambient `gotcha` memory.
    let (is_err, discarded) = call_tool(
        &client,
        &base,
        "bridge_goal_experiment_upsert",
        json!({
            "experiment_id": exp1_id,
            "goal_id": goal.id,
            "status": "discarded",
            "result_value": 485.5,
            "outcome_notes": "Unbounded cache caused memory spikes and regressed tail latency."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "discarded upsert failed: {discarded}");
    assert_eq!(
        discarded["experiment"]["title"],
        "Unbounded in-memory query cache"
    );
    assert_eq!(discarded["experiment"]["delta"], 65.5);
    let gotcha_mem_id = discarded["memory_id"]
        .as_str()
        .expect("gotcha memory_id")
        .to_string();
    assert_eq!(discarded["experiment"]["memory_id"], gotcha_mem_id);

    let gotcha_mem = store
        .get_memory(&gotcha_mem_id)
        .await
        .unwrap()
        .expect("gotcha memory stored");
    assert_eq!(gotcha_mem.kind, "gotcha");
    assert_eq!(gotcha_mem.recall, MemoryRecallMode::Ambient);
    assert_eq!(gotcha_mem.concepts, vec!["discarded", "experiment", "goal"]);
    assert_eq!(
        gotcha_mem.links,
        vec![MemoryLink {
            rel: MemoryLinkRel::Evidence,
            target: format!("goal:{}", goal.id),
        }]
    );
    assert_eq!(
        gotcha_mem.title,
        "Experiment (discarded): Unbounded in-memory query cache"
    );
    assert!(
        gotcha_mem
            .body
            .contains("Caching raw rows cuts p95 by 50%.")
    );
    assert!(gotcha_mem.body.contains("baseline=420"));
    assert!(gotcha_mem.body.contains("result=485.5"));
    assert!(gotcha_mem.body.contains("delta=+65.5"));
    assert!(
        gotcha_mem
            .body
            .contains("Unbounded cache caused memory spikes")
    );
    assert_eq!(hooks.mutated.lock().unwrap().len(), 1);

    // 3. Re-upserting the same experiment NEVER creates a duplicate memory.
    let (is_err, reupserted) = call_tool(
        &client,
        &base,
        "bridge_goal_experiment_upsert",
        json!({
            "experiment_id": exp1_id,
            "goal_id": goal.id,
            "status": "discarded",
            "outcome_notes": "Updated notes after second benchmark confirmation."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "re-upsert failed: {reupserted}");
    assert_eq!(reupserted["memory_id"], gotcha_mem_id);
    assert_eq!(reupserted["experiment"]["memory_id"], gotcha_mem_id);
    assert!(reupserted["memory"].is_null());
    assert_eq!(
        store
            .list_memories(MemoryFilter {
                project_slug: Some("alpha".to_string()),
                ..Default::default()
            })
            .await
            .unwrap()
            .len(),
        1
    );

    // 4. Direct `kept` experiment with `outcome_notes` auto-captures an Ambient `decision` memory.
    let (is_err, kept) = call_tool(
        &client,
        &base,
        "bridge_goal_experiment_upsert",
        json!({
            "goal_id": goal.id,
            "title": "Covering index on query filter columns",
            "hypothesis": "Avoiding full table scans cuts p95 under 50ms.",
            "status": "kept",
            "baseline_value": 420.0,
            "result_value": 38.0,
            "pr_number": 91,
            "outcome_notes": "Covering index dropped p95 to 38ms with negligible write cost."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "kept upsert failed: {kept}");
    let decision_mem_id = kept["memory_id"]
        .as_str()
        .expect("decision memory_id")
        .to_string();
    let decision_mem = store
        .get_memory(&decision_mem_id)
        .await
        .unwrap()
        .expect("decision memory stored");
    assert_eq!(decision_mem.kind, "decision");
    assert_eq!(decision_mem.recall, MemoryRecallMode::Ambient);
    assert_eq!(decision_mem.concepts, vec!["experiment", "goal", "kept"]);
    assert_eq!(
        decision_mem.title,
        "Experiment (kept): Covering index on query filter columns"
    );
    assert!(decision_mem.body.contains("delta=-382"));
    assert!(decision_mem.body.contains("PR:** #91"));

    // 5. Kept/discarded without non-empty outcome_notes creates no memory.
    let (is_err, no_notes) = call_tool(
        &client,
        &base,
        "bridge_goal_experiment_upsert",
        json!({
            "goal_id": goal.id,
            "title": "Blank notes experiment",
            "hypothesis": "No notes yet.",
            "status": "kept",
            "outcome_notes": "   "
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert!(no_notes["memory_id"].is_null());

    // 6. Long experiment title (> 160 chars, <= 200 chars) safely truncates memory title <= 160.
    let long_title = "a".repeat(190);
    let (is_err, long_exp) = call_tool(
        &client,
        &base,
        "bridge_goal_experiment_upsert",
        json!({
            "goal_id": goal.id,
            "title": long_title,
            "hypothesis": "Long title check.",
            "status": "discarded",
            "outcome_notes": "Still captures memory safely without violating title length."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "long-title experiment failed: {long_exp}");
    let long_mem_id = long_exp["memory_id"].as_str().expect("long mem id");
    let long_mem = store.get_memory(long_mem_id).await.unwrap().unwrap();
    assert!(long_mem.title.chars().count() <= MAX_MEMORY_TITLE_CHARS);

    // 7. bridge_goal_experiment_list filters by status and respects limit.
    let (is_err, kept_list) = call_tool(
        &client,
        &base,
        "bridge_goal_experiment_list",
        json!({ "goal_id": goal.id, "status": "kept" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(kept_list["goal_id"], goal.id);
    assert_eq!(kept_list["experiments"].as_array().unwrap().len(), 2);

    let (is_err, limited) = call_tool(
        &client,
        &base,
        "bridge_goal_experiment_list",
        json!({ "goal_id": goal.id, "limit": 1 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(limited["experiments"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn goal_meeting_finalize_persists_recap_and_validates_state() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let goal = seed_checklist_goal(&store, "alpha").await;
    let committing = seed_meeting(&store, &goal.id, "fin-1", GoalMeetingStatus::Committing).await;

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("agent-alpha", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, out) = call_tool(
        &client,
        &base,
        "bridge_goal_meeting_finalize",
        json!({
            "meeting_id": committing.id,
            "summary": "Converged on Phase 1 milestones and verification plan.",
            "decisions": ["Use covering index", "   "],
            "tasks_created": ["item-101: Add covering index"],
            "blockers": ["Waiting on staging benchmark fixture"],
            "experiments_proposed": ["Test WAL checkpoint cadence"],
            "needs_human": ["Approve staging benchmark quota"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "finalize committing meeting failed: {out}");
    assert_eq!(out["meeting"]["status"], "completed");
    assert_eq!(
        out["recap"]["summary"],
        "Converged on Phase 1 milestones and verification plan."
    );
    assert_eq!(out["recap"]["decisions"], json!(["Use covering index"]));
    assert_eq!(
        out["recap"]["tasks_created"],
        json!(["item-101: Add covering index"])
    );
    assert_eq!(
        out["recap"]["blockers"],
        json!(["Waiting on staging benchmark fixture"])
    );
    assert_eq!(
        out["recap"]["experiments_proposed"],
        json!(["Test WAL checkpoint cadence"])
    );
    assert_eq!(
        out["recap"]["needs_human"],
        json!(["Approve staging benchmark quota"])
    );

    // Finalizing an already-completed meeting must return conflict.
    let (is_err, repeat) = call_tool(
        &client,
        &base,
        "bridge_goal_meeting_finalize",
        json!({
            "meeting_id": committing.id,
            "summary": "Duplicate finalize attempt"
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(repeat["code"], "conflict");

    // Finalizing from Discussing state is also allowed.
    let discussing = seed_meeting(&store, &goal.id, "fin-2", GoalMeetingStatus::Discussing).await;
    let (is_err, out2) = call_tool(
        &client,
        &base,
        "bridge_goal_meeting_finalize",
        json!({
            "meeting_id": discussing.id,
            "summary": "Quick convergence in discussion round."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "finalize discussing meeting failed: {out2}");
    assert_eq!(out2["meeting"]["status"], "completed");

    // Cancelled and failed meetings reject finalize with conflict.
    for (idx, status) in [
        (3, GoalMeetingStatus::Cancelled),
        (4, GoalMeetingStatus::Failed),
    ] {
        let terminal = seed_meeting(&store, &goal.id, &format!("fin-{idx}"), status).await;
        let (is_err, err_out) = call_tool(
            &client,
            &base,
            "bridge_goal_meeting_finalize",
            json!({
                "meeting_id": terminal.id,
                "summary": "Should not finalize terminal meeting"
            }),
        )
        .await
        .unwrap();
        assert!(is_err);
        assert_eq!(err_out["code"], "conflict");
    }

    // Unknown meeting returns not_found.
    let (is_err, missing) = call_tool(
        &client,
        &base,
        "bridge_goal_meeting_finalize",
        json!({
            "meeting_id": "mtg-does-not-exist",
            "summary": "Missing meeting"
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(missing["code"], "not_found");
}

#[tokio::test]
async fn goal_get_enrichment_and_goal_link_checklist_item_id() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let goal = seed_checklist_goal(&store, "alpha").await;
    let item_id = seed_task_item(&store, "alpha", "Build smoke script").await;

    // Seed 1 meeting config, 5 completed meetings + 1 active meeting (6 total -> capped at 5).
    store
        .upsert_goal_meeting_config(UpsertGoalMeetingConfig {
            id: None,
            goal_id: goal.id.clone(),
            title: "Strategy Sync".to_string(),
            enabled: true,
            schedule_kind: GoalMeetingScheduleKind::OnQueueEmpty,
            interval_mins: None,
            participants: Vec::new(),
            scribe_agent_id: Some("agent-alpha".to_string()),
            agenda_prompt: "Plan next steps".to_string(),
            discussion_rounds: 2,
            max_turns: 8,
            allow_actions: true,
            post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
        })
        .await
        .unwrap();

    for i in 1..=5 {
        seed_meeting(
            &store,
            &goal.id,
            &format!("hist-{i}"),
            GoalMeetingStatus::Completed,
        )
        .await;
    }
    let active_mtg =
        seed_meeting(&store, &goal.id, "active-6", GoalMeetingStatus::Committing).await;

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("agent-alpha", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Link work item targeting specific checklist_item_id.
    let (is_err, linked) = call_tool(
        &client,
        &base,
        "bridge_goal_link",
        json!({
            "action": "add",
            "goal_id": goal.id,
            "target_kind": "item",
            "target_id": item_id,
            "checklist_item_id": "chk-1"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "goal_link with checklist_item_id failed: {linked}");
    assert_eq!(linked["link"]["checklist_item_id"], "chk-1");

    // Submit 1 step sign-off and create 22 experiments (get caps at 20).
    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_goal_step_submit",
        json!({
            "goal_id": goal.id,
            "checklist_item_id": "chk-1",
            "summary": "Smoke script verified"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);

    for i in 1..=22 {
        let (is_err, _) = call_tool(
            &client,
            &base,
            "bridge_goal_experiment_upsert",
            json!({
                "goal_id": goal.id,
                "title": format!("Experiment #{i}"),
                "hypothesis": "Testing hypothesis"
            }),
        )
        .await
        .unwrap();
        assert!(!is_err);
    }

    let (is_err, fetched) = call_tool(
        &client,
        &base,
        "bridge_goal_get",
        json!({ "goal_id": goal.id }),
    )
    .await
    .unwrap();
    assert!(!is_err, "goal_get failed: {fetched}");
    assert_eq!(fetched["goal"]["links"][0]["checklist_item_id"], "chk-1");
    assert_eq!(fetched["meeting_configs"].as_array().unwrap().len(), 1);
    assert_eq!(fetched["active_meeting"]["id"], active_mtg.id);
    assert_eq!(fetched["meetings"].as_array().unwrap().len(), 5);
    assert_eq!(fetched["step_submissions"].as_array().unwrap().len(), 1);
    assert_eq!(fetched["experiments"].as_array().unwrap().len(), 20);
}

fn member_caller(agent_id: &str, roles: BTreeMap<String, MemberRole>) -> McpCaller {
    let mut caller = make_caller(agent_id, AgentRole::Agent);
    caller.member = Some(Arc::new(MemberScope {
        member_id: format!("mem-{agent_id}"),
        display_name: agent_id.to_string(),
        roles,
    }));
    caller
}

#[tokio::test]
async fn member_scoping_and_held_turn_isolation_for_new_goal_tools() {
    let store = sqlite_store_with_projects(&["alpha", "beta"]).await;
    let alpha_goal = seed_checklist_goal(&store, "alpha").await;
    let beta_goal = seed_checklist_goal(&store, "beta").await;
    let alpha_item = seed_task_item(&store, "alpha", "Alpha task").await;
    let beta_item = seed_task_item(&store, "beta", "Beta task").await;
    let alpha_att = seed_attachment(&store, "alpha", "alpha.txt").await;
    let beta_att = seed_attachment(&store, "beta", "beta.txt").await;
    let alpha_meeting = seed_meeting(
        &store,
        &alpha_goal.id,
        "scope-alpha",
        GoalMeetingStatus::Committing,
    )
    .await;
    let beta_meeting = seed_meeting(
        &store,
        &beta_goal.id,
        "scope-beta",
        GoalMeetingStatus::Committing,
    )
    .await;

    // 1. Viewer on alpha: can list experiments on alpha, blocked on mutations & on beta.
    let viewer_state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let viewer_caller = member_caller(
        "member-viewer",
        BTreeMap::from([("alpha".to_string(), MemberRole::Viewer)]),
    );
    let (viewer_addr, _h1) = spawn_mcp_server(viewer_state, Some(viewer_caller))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let viewer_base = format!("http://{viewer_addr}");

    let (is_err, ok_list) = call_tool(
        &client,
        &viewer_base,
        "bridge_goal_experiment_list",
        json!({ "goal_id": alpha_goal.id }),
    )
    .await
    .unwrap();
    assert!(!is_err, "viewer must read alpha experiments: {ok_list}");

    for (tool, args) in [
        (
            "bridge_goal_experiment_list",
            json!({ "goal_id": beta_goal.id }),
        ),
        (
            "bridge_goal_step_submit",
            json!({ "goal_id": alpha_goal.id, "checklist_item_id": "chk-1", "summary": "No" }),
        ),
        (
            "bridge_goal_experiment_upsert",
            json!({ "goal_id": alpha_goal.id, "title": "No", "hypothesis": "No" }),
        ),
        (
            "bridge_goal_meeting_finalize",
            json!({ "meeting_id": alpha_meeting.id, "summary": "No" }),
        ),
    ] {
        let (is_err, body) = call_tool(&client, &viewer_base, tool, args).await.unwrap();
        assert!(is_err, "viewer must be forbidden on {tool}");
        assert_eq!(body["code"], "forbidden", "{tool}: {body}");
    }

    // 2. Contributor on alpha: allowed on alpha, blocked on beta & cross-project IDs.
    let contrib_state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let contrib_caller = member_caller(
        "member-contrib",
        BTreeMap::from([("alpha".to_string(), MemberRole::Contributor)]),
    );
    let (contrib_addr, _h2) = spawn_mcp_server(contrib_state, Some(contrib_caller))
        .await
        .unwrap();
    let contrib_base = format!("http://{contrib_addr}");

    // Cross-project item_ids & attachment_ids rejected at member gate.
    for args in [
        json!({
            "goal_id": alpha_goal.id,
            "checklist_item_id": "chk-1",
            "summary": "Cross project item",
            "item_ids": [beta_item]
        }),
        json!({
            "goal_id": alpha_goal.id,
            "checklist_item_id": "chk-1",
            "summary": "Cross project attachment",
            "attachment_ids": [beta_att]
        }),
    ] {
        let (is_err, body) = call_tool(&client, &contrib_base, "bridge_goal_step_submit", args)
            .await
            .unwrap();
        assert!(is_err);
        assert_eq!(body["code"], "forbidden", "{body}");
    }

    // Same-project step submit, experiment upsert, and meeting finalize (anchored by meeting_id!) succeed.
    let (is_err, ok_step) = call_tool(
        &client,
        &contrib_base,
        "bridge_goal_step_submit",
        json!({
            "goal_id": alpha_goal.id,
            "checklist_item_id": "chk-1",
            "summary": "Valid alpha submission",
            "item_ids": [alpha_item],
            "attachment_ids": [alpha_att]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "contributor step_submit failed: {ok_step}");

    let (is_err, ok_exp) = call_tool(
        &client,
        &contrib_base,
        "bridge_goal_experiment_upsert",
        json!({
            "goal_id": alpha_goal.id,
            "title": "Alpha experiment",
            "hypothesis": "Works in alpha"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "contributor experiment_upsert failed: {ok_exp}");

    // Beta meeting_id rejected, alpha meeting_id allowed!
    let (is_err, bad_mtg) = call_tool(
        &client,
        &contrib_base,
        "bridge_goal_meeting_finalize",
        json!({ "meeting_id": beta_meeting.id, "summary": "Cross project finalize" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(bad_mtg["code"], "forbidden");

    let (is_err, ok_mtg) = call_tool(
        &client,
        &contrib_base,
        "bridge_goal_meeting_finalize",
        json!({ "meeting_id": alpha_meeting.id, "summary": "Finalized alpha meeting" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "contributor meeting_finalize failed: {ok_mtg}");
    assert_eq!(ok_mtg["meeting"]["status"], "completed");

    // 3. Held dispatched turn scoped to alpha allows alpha meeting_id and blocks beta meeting_id.
    let held_projects = BTreeSet::from(["alpha".to_string()]);
    let access = tool_access("bridge_goal_meeting_finalize");
    let alpha_fields = vec![(
        "meeting_id".to_string(),
        Value::String(alpha_meeting.id.clone()),
    )];
    let beta_fields = vec![(
        "meeting_id".to_string(),
        Value::String(beta_meeting.id.clone()),
    )];
    assert!(
        authorize_held_turn(store.as_ref(), &held_projects, access, &alpha_fields)
            .await
            .is_ok()
    );
    assert!(
        authorize_held_turn(store.as_ref(), &held_projects, access, &beta_fields)
            .await
            .is_err()
    );
}
