//! Claim-time guards: goal turn budgets, and one editing turn at a time per pull request or item.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    AddGoalLink, AgentRole, BridgeStore, ClaimDispatch, CompleteDispatchRun, CreateGoal,
    CreateItem, DispatchRouteFilter, DispatchRunState, GOAL_BUDGET_CLAIM_REASON, GoalKind,
    GoalLinkKind, GoalStatus, ItemKind, MessageSource, PermissionProfile, PostMessage, Priority,
    SessionState, UpsertProject, WORK_BUSY_CLAIM_REASON, WorkItem,
};
use bridge_store::SqliteStore;

async fn store() -> SqliteStore {
    let store = SqliteStore::open_in_memory().expect("open store");
    store
        .upsert_project(UpsertProject {
            slug: "bridge".into(),
            name: "Bridge".into(),
            repo: None,
            default_branch: None,
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .expect("project");
    store
}

async fn item(store: &SqliteStore, parent: Option<&str>, pr: Option<u64>) -> WorkItem {
    store
        .create_item(CreateItem {
            project_slug: "bridge".into(),
            external_id: None,
            title: "Task".into(),
            kind: ItemKind::Task,
            status: None,
            priority: Priority::P2,
            description: String::new(),
            author_id: "zane".into(),
            author_model: None,
            pr_number: pr,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            parent_id: parent.map(ToString::to_string),
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
        })
        .await
        .expect("item")
}

async fn post(store: &SqliteStore, role: AgentRole, source: MessageSource, body: &str) -> i64 {
    store
        .post_message(PostMessage {
            project_slug: "bridge".into(),
            channel: "general".into(),
            author_id: "someone".into(),
            author_display: None,
            author_role: Some(role),
            body: body.into(),
            mentions: Vec::new(),
            source,
            external_ref: None,
        })
        .await
        .expect("post")
        .seq
}

async fn agent_message(store: &SqliteStore, body: &str) -> i64 {
    post(store, AgentRole::Agent, MessageSource::Mcp, body).await
}

fn claim(agent: &str, scope: &str, seq: i64, profile: PermissionProfile) -> ClaimDispatch {
    ClaimDispatch {
        agent_id: agent.into(),
        project_slug: "bridge".into(),
        scope_key: scope.into(),
        reply_channel: "general".into(),
        runtime: "claude".into(),
        cwd: "/tmp".into(),
        worktree_branch: None,
        permission_profile: profile,
        preassigned_session_id: None,
        trigger_seq: seq,
        trigger_source: MessageSource::Mcp,
        trigger_author_id: "someone".into(),
        trigger_author_role: Some(AgentRole::Agent),
        coalesced_seqs: Vec::new(),
        worker_id: "worker".into(),
        force_rotate: false,
        streams_events: false,
    }
}

/// Claims a turn for a new agent message; returns why it was refused, or the run id.
async fn try_claim(
    store: &SqliteStore,
    agent: &str,
    scope: &str,
    profile: PermissionProfile,
) -> Result<String, String> {
    let seq = agent_message(store, "go").await;
    let outcome = store
        .claim_dispatch(claim(agent, scope, seq, profile))
        .await
        .expect("claim");
    match outcome.run {
        Some(run) => Ok(run.id),
        None => Err(outcome.reason.expect("reason")),
    }
}

async fn finish(store: &SqliteStore, run_id: &str) {
    store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run_id.into(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: false,
            summary: None,
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await
        .expect("complete");
}

async fn goal(store: &SqliteStore, budget: u32, item_id: &str) -> String {
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".into(),
            title: "Goal".into(),
            statement: String::new(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: Vec::new(),
            daily_turn_budget: Some(budget),
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "zane".into(),
        })
        .await
        .expect("goal");
    store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: item_id.into(),
            created_by: "zane".into(),
        })
        .await
        .expect("link");
    goal.id
}

#[tokio::test]
async fn goal_scope_keys_cover_linked_items_their_children_and_prs() {
    let store = store().await;
    let parent = item(&store, None, Some(92)).await;
    let child_pr = item(&store, Some(&parent.id), Some(95)).await;
    let child_task = item(&store, Some(&parent.id), None).await;
    item(&store, None, Some(99)).await;
    let goal_id = goal(&store, 5, &parent.id).await;
    // A PR tied to a goal task only by its body counts too.
    store
        .record_pr_task_refs("bridge", 96, std::slice::from_ref(&child_task.id))
        .await
        .unwrap();
    // Every goal gets its own thread, and turns there count against it too.
    let thread_id = store
        .get_goal(&goal_id)
        .await
        .unwrap()
        .and_then(|goal| goal.thread_id)
        .expect("the goal's thread");

    let mut expected = vec![
        format!("thread:{thread_id}"),
        format!("item:{}", parent.id),
        format!("item:{}", child_pr.id),
        format!("item:{}", child_task.id),
        "pr:92".to_string(),
        "pr:95".to_string(),
        "pr:96".to_string(),
    ];
    if let Some(tid) = store
        .get_goal(&goal_id)
        .await
        .unwrap()
        .and_then(|g| g.thread_id)
    {
        expected.push(format!("thread:{tid}"));
    }
    expected.sort();
    assert_eq!(store.goal_scope_keys(&goal_id).await.unwrap(), expected);
}

#[tokio::test]
async fn a_spent_goal_budget_holds_agent_turns_in_every_goal_scope() {
    let store = store().await;
    let task = item(&store, None, Some(7)).await;
    goal(&store, 2, &task.id).await;
    let scope = format!("item:{}", task.id);
    let read = PermissionProfile::ReadReviewReply;

    finish(&store, &try_claim(&store, "a", &scope, read).await.unwrap()).await;
    assert!(
        !store
            .goal_budget_spent("bridge", &scope, Vec::new())
            .await
            .unwrap()
    );
    // A turn still waiting to start takes the last one.
    assert!(
        store
            .goal_budget_spent("bridge", &scope, vec![scope.clone()])
            .await
            .unwrap()
    );
    finish(&store, &try_claim(&store, "a", "pr:7", read).await.unwrap()).await;

    for refused in [scope.as_str(), "pr:7"] {
        assert_eq!(
            try_claim(&store, "b", refused, read).await.unwrap_err(),
            GOAL_BUDGET_CLAIM_REASON
        );
    }
    // Work outside the goal is unaffected.
    try_claim(&store, "b", "channel:general", read)
        .await
        .unwrap();

    // A message the system or a session wrote with an admin's role is not the owner asking.
    for source in [MessageSource::System, MessageSource::Dispatched] {
        let seq = post(&store, AgentRole::Admin, source, "go").await;
        let outcome = store
            .claim_dispatch(claim("b", &scope, seq, read))
            .await
            .unwrap();
        assert_eq!(outcome.reason.as_deref(), Some(GOAL_BUDGET_CLAIM_REASON));
    }

    // The owner asking runs it, even batched behind an agent's later message.
    let asked = post(&store, AgentRole::Admin, MessageSource::Web, "go").await;
    let latest = agent_message(&store, "and this").await;
    let mut batch = claim("b", &scope, latest, read);
    batch.coalesced_seqs = vec![asked];
    assert!(store.claim_dispatch(batch).await.unwrap().claimed);
}

#[tokio::test]
async fn only_one_editing_turn_runs_on_a_pr_or_item() {
    let store = store().await;
    let task = item(&store, None, Some(41)).await;
    let other = item(&store, None, Some(42)).await;
    let scope = format!("item:{}", task.id);
    let edit = PermissionProfile::WorktreeEdit;
    let read = PermissionProfile::ReadReviewReply;

    let run = try_claim(&store, "a", &scope, edit).await.unwrap();

    // Another agent in the item, and either agent from #reviews, wait.
    for (agent, wanted) in [("b", scope.as_str()), ("a", "pr:41"), ("b", "pr:41")] {
        assert_eq!(
            try_claim(&store, agent, wanted, edit).await.unwrap_err(),
            WORK_BUSY_CLAIM_REASON,
            "{agent} in {wanted}"
        );
    }
    // So does a thread turn whose message names just that PR.
    let naming = agent_message(&store, "please fix #41").await;
    let outcome = store
        .claim_dispatch(claim("b", "thread:t1", naming, edit))
        .await
        .unwrap();
    assert_eq!(outcome.reason.as_deref(), Some(WORK_BUSY_CLAIM_REASON));

    // Reading, other work, and messages that name several PRs or none carry on.
    try_claim(&store, "b", "pr:41", read).await.unwrap();
    try_claim(&store, "b", &format!("item:{}", other.id), edit)
        .await
        .unwrap();
    let comparing = agent_message(&store, "compare #41 and #43").await;
    assert!(
        store
            .claim_dispatch(claim("c", "thread:t2", comparing, edit))
            .await
            .unwrap()
            .claimed
    );
    try_claim(&store, "c", "channel:general", edit)
        .await
        .unwrap();

    finish(&store, &run).await;
    try_claim(&store, "a", "pr:41", edit).await.unwrap();
    assert_eq!(
        try_claim(&store, "c", &scope, edit).await.unwrap_err(),
        WORK_BUSY_CLAIM_REASON
    );

    // Resetting a stuck session frees the work its run never gave up.
    let stuck = store
        .list_session_routes(DispatchRouteFilter {
            project_slug: None,
            agent_id: Some("a".into()),
            scope_key: Some("pr:41".into()),
        })
        .await
        .unwrap();
    store.reset_session_route(&stuck[0].id).await.unwrap();
    try_claim(&store, "c", &scope, edit).await.unwrap();
}

#[tokio::test]
async fn a_batched_thread_turn_keeps_the_pr_an_earlier_message_named() {
    let store = store().await;
    let task = item(&store, None, Some(41)).await;
    let scope = format!("item:{}", task.id);
    let edit = PermissionProfile::WorktreeEdit;
    let naming = agent_message(&store, "please fix #41").await;
    let follow_up = agent_message(&store, "also check clippy").await;
    let mut batch = claim("b", "thread:t1", follow_up, edit);
    batch.coalesced_seqs = vec![naming];

    // The batch can't start while #41 is being edited.
    let run = try_claim(&store, "a", &scope, edit).await.unwrap();
    let outcome = store.claim_dispatch(batch.clone()).await.unwrap();
    assert_eq!(outcome.reason.as_deref(), Some(WORK_BUSY_CLAIM_REASON));
    finish(&store, &run).await;

    // Once running, it holds #41 itself.
    assert!(store.claim_dispatch(batch).await.unwrap().claimed);
    assert_eq!(
        try_claim(&store, "a", &scope, edit).await.unwrap_err(),
        WORK_BUSY_CLAIM_REASON
    );
}

#[tokio::test]
async fn a_reset_sessions_abandoned_run_stays_abandoned() {
    let store = store().await;
    let task = item(&store, None, Some(41)).await;
    let edit = PermissionProfile::WorktreeEdit;

    try_claim(&store, "a", "pr:41", edit).await.unwrap();
    let stuck = store
        .list_session_routes(DispatchRouteFilter {
            project_slug: None,
            agent_id: Some("a".into()),
            scope_key: Some("pr:41".into()),
        })
        .await
        .unwrap();
    store.reset_session_route(&stuck[0].id).await.unwrap();

    // The route working again, on a turn that doesn't edit, leaves #41 free.
    try_claim(&store, "a", "pr:41", PermissionProfile::ReadReviewReply)
        .await
        .unwrap();
    try_claim(&store, "c", &format!("item:{}", task.id), edit)
        .await
        .unwrap();
}
