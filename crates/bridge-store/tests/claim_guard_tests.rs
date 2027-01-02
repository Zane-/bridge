//! Claim-time guards: goal turn budgets, and one editing turn at a time per pull request or item.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    AddGoalLink, AgentRole, BridgeStore, ClaimDispatch, CompleteDispatchRun, CreateGoal,
    CreateGoalMeeting, CreateItem, CreateMilestone, CreateThread, DispatchRouteFilter,
    DispatchRunState, GOAL_BUDGET_CLAIM_REASON, GoalKind, GoalLinkKind, GoalMeetingPostMode,
    GoalMeetingTriggerKind, GoalStatus, ItemKind, MessageSource, MilestoneStatus,
    PermissionProfile, PostMessage, Priority, SessionState, UpsertProject, WORK_BUSY_CLAIM_REASON,
    WorkItem,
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
            is_fork: false,
            parent_id: parent.map(ToString::to_string),
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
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
            checklist_item_id: None,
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

async fn item_in_milestone(
    store: &SqliteStore,
    parent: Option<&str>,
    milestone: Option<&str>,
    pr: Option<u64>,
) -> WorkItem {
    store
        .create_item(CreateItem {
            project_slug: "bridge".into(),
            external_id: None,
            title: "Milestone task".into(),
            kind: ItemKind::Task,
            status: None,
            priority: Priority::P2,
            description: String::new(),
            author_id: "owner".into(),
            author_model: None,
            pr_number: pr,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: parent.map(ToString::to_string),
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: milestone.map(ToString::to_string),
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .expect("milestone item")
}

async fn create_milestone(store: &SqliteStore, title: &str, sort_order: i64) -> String {
    store
        .create_milestone(CreateMilestone {
            project_slug: "bridge".into(),
            title: title.into(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(sort_order),
            auto_drive: false,
            created_by: "owner".into(),
        })
        .await
        .expect("milestone")
        .id
}

async fn link_milestone(store: &SqliteStore, goal_id: &str, milestone_id: &str) {
    store
        .add_goal_link(AddGoalLink {
            goal_id: goal_id.into(),
            target_kind: GoalLinkKind::Milestone,
            target_id: milestone_id.into(),
            checklist_item_id: None,
            created_by: "owner".into(),
        })
        .await
        .expect("link milestone");
}

async fn add_meeting_with_thread(
    store: &SqliteStore,
    goal_id: &str,
    trigger_ref: &str,
    with_thread: bool,
) -> Option<String> {
    let thread_id = if with_thread {
        Some(
            store
                .create_thread(CreateThread {
                    project_slug: "bridge".into(),
                    title: format!("[Meeting] {trigger_ref}"),
                    body: "Discuss next wave".into(),
                    category: Some("goals".into()),
                    author_id: "owner".into(),
                    author_model: None,
                    tags: vec!["goal".into(), "goal-meeting".into()],
                    pinned: false,
                })
                .await
                .expect("meeting thread")
                .id,
        )
    } else {
        None
    };
    store
        .create_goal_meeting(CreateGoalMeeting {
            goal_id: goal_id.into(),
            config_id: None,
            title: format!("Meeting {trigger_ref}"),
            trigger_kind: GoalMeetingTriggerKind::Manual,
            trigger_ref: trigger_ref.into(),
            post_mode: if with_thread {
                GoalMeetingPostMode::LinkedThreadWithRecap
            } else {
                GoalMeetingPostMode::GoalThreadInline
            },
            transcript_thread_id: thread_id.clone(),
            participants: Vec::new(),
            scribe_agent_id: None,
            agenda_prompt: String::new(),
            allow_actions: true,
            discussion_rounds: 2,
            max_turns: 6,
            skip_if_active: false,
        })
        .await
        .expect("goal meeting");
    thread_id
}

#[tokio::test]
async fn goal_scope_keys_include_milestone_items_children_prs_and_meeting_threads() {
    let store = store().await;
    let linked_ms = create_milestone(&store, "Linked milestone", 1).await;
    let other_ms = create_milestone(&store, "Unrelated milestone", 2).await;

    let direct_item = item_in_milestone(&store, None, None, Some(101)).await;
    let ms_item = item_in_milestone(&store, None, Some(&linked_ms), Some(102)).await;
    // Child of milestone item has no milestone_id of its own, yet still inherits goal scope.
    let ms_child = item_in_milestone(&store, Some(&ms_item.id), None, Some(103)).await;
    let ms_child_ref = item_in_milestone(&store, Some(&ms_item.id), None, None).await;
    let _unrelated = item_in_milestone(&store, None, Some(&other_ms), Some(199)).await;

    store
        .record_pr_task_refs("bridge", 104, std::slice::from_ref(&ms_child_ref.id))
        .await
        .unwrap();

    let goal_id = goal(&store, 5, &direct_item.id).await;
    link_milestone(&store, &goal_id, &linked_ms).await;

    let meeting_thread_id = add_meeting_with_thread(&store, &goal_id, "manual:1", true)
        .await
        .expect("meeting thread id");
    // Meeting without a transcript thread must not emit a blank thread scope.
    add_meeting_with_thread(&store, &goal_id, "manual:2", false).await;

    let goal_thread_id = store
        .get_goal(&goal_id)
        .await
        .unwrap()
        .and_then(|g| g.thread_id)
        .expect("goal tracking thread");

    let mut expected = vec![
        format!("thread:{goal_thread_id}"),
        format!("thread:{meeting_thread_id}"),
        format!("item:{}", direct_item.id),
        format!("item:{}", ms_item.id),
        format!("item:{}", ms_child.id),
        format!("item:{}", ms_child_ref.id),
        "pr:101".to_string(),
        "pr:102".to_string(),
        "pr:103".to_string(),
        "pr:104".to_string(),
    ];
    expected.sort();
    assert_eq!(store.goal_scope_keys(&goal_id).await.unwrap(), expected);
}

#[tokio::test]
async fn goal_budget_enforces_milestone_items_and_meeting_transcript_turns() {
    let store = store().await;
    let linked_ms = create_milestone(&store, "Milestone budget test", 1).await;
    let direct_item = item_in_milestone(&store, None, None, None).await;
    let ms_item = item_in_milestone(&store, None, Some(&linked_ms), Some(77)).await;
    let ms_child = item_in_milestone(&store, Some(&ms_item.id), None, None).await;

    // Daily turn budget = 2 across the goal's items, milestone items, PRs, and meeting threads.
    let goal_id = goal(&store, 2, &direct_item.id).await;
    link_milestone(&store, &goal_id, &linked_ms).await;
    let meeting_thread_id = add_meeting_with_thread(&store, &goal_id, "manual:budget-1", true)
        .await
        .expect("meeting thread id");

    let read = PermissionProfile::ReadReviewReply;
    let meeting_scope = format!("thread:{meeting_thread_id}");
    let ms_item_scope = format!("item:{}", ms_item.id);
    let ms_child_scope = format!("item:{}", ms_child.id);

    // Turn 1 happens inside the dedicated meeting transcript thread.
    let r1 = try_claim(&store, "agent-a", &meeting_scope, read)
        .await
        .unwrap();
    finish(&store, &r1).await;
    assert!(
        !store
            .goal_budget_spent("bridge", &ms_item_scope, Vec::new())
            .await
            .unwrap()
    );
    // One waiting turn in the milestone item consumes the remaining turn.
    assert!(
        store
            .goal_budget_spent("bridge", &meeting_scope, vec![ms_item_scope.clone()])
            .await
            .unwrap()
    );

    // Turn 2 happens on the child of the milestone-linked item.
    let r2 = try_claim(&store, "agent-a", &ms_child_scope, read)
        .await
        .unwrap();
    finish(&store, &r2).await;

    // Budget (2) is now spent across meeting thread, direct item, milestone item, child, and PR.
    for refused in [
        meeting_scope.as_str(),
        &format!("item:{}", direct_item.id),
        ms_item_scope.as_str(),
        ms_child_scope.as_str(),
        "pr:77",
    ] {
        assert!(
            store
                .goal_budget_spent("bridge", refused, Vec::new())
                .await
                .unwrap(),
            "expected budget spent for {refused}"
        );
        assert_eq!(
            try_claim(&store, "agent-b", refused, read)
                .await
                .unwrap_err(),
            GOAL_BUDGET_CLAIM_REASON,
            "expected claim refusal for {refused}"
        );
    }
}
