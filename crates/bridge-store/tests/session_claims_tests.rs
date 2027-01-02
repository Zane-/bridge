//! Regression tests for same-agent cross-session claim leases, active-item edit guards,
//! claim-scoped `work_is_taken`, work-queue handout scoping, and wakeup suppression.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::assert_is_empty)]

use bridge_core::{
    ActingSession, AgentRole, BridgeError, BridgeStore, ClaimDispatch, ClaimItem, CloseHandout,
    CompleteDispatchRun, CreateItem, DispatchRunState, HandOutTask, HandoutState, ItemKind,
    ItemStatus, MessageSource, PermissionProfile, PostMessage, Priority, ReadMessagesFilter,
    ReleaseItem, SessionState, UpdateItem, UpsertProject, WORK_BUSY_CLAIM_REASON, WorkItem,
    rfc3339_after_secs,
};
use bridge_store::SqliteStore;

async fn setup_store() -> SqliteStore {
    let store = SqliteStore::open_in_memory().expect("open store");
    for (slug, name) in [("bridge", "Bridge"), ("other", "Other")] {
        store
            .upsert_project(UpsertProject {
                slug: slug.into(),
                name: name.into(),
                repo: None,
                default_branch: None,
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .unwrap();
    }
    store
}

async fn make_item(
    store: &SqliteStore,
    project: &str,
    status: ItemStatus,
    blocked_by: Vec<String>,
) -> WorkItem {
    store
        .create_item(CreateItem {
            project_slug: project.into(),
            external_id: None,
            title: "Task".into(),
            kind: ItemKind::Task,
            status: Some(status),
            priority: Priority::P2,
            description: String::new(),
            author_id: "zane".into(),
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
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .unwrap()
}

async fn post_msg(store: &SqliteStore, project: &str, channel: &str) -> i64 {
    store
        .post_message(PostMessage {
            project_slug: project.into(),
            channel: channel.into(),
            author_id: "zane".into(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "go".into(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .unwrap()
        .seq
}

async fn start_run(
    store: &SqliteStore,
    agent_id: &str,
    project: &str,
    scope_key: &str,
    profile: PermissionProfile,
) -> String {
    let seq = post_msg(store, project, "general").await;
    let outcome = store
        .claim_dispatch(ClaimDispatch {
            agent_id: agent_id.into(),
            project_slug: project.into(),
            scope_key: scope_key.into(),
            reply_channel: "general".into(),
            runtime: "claude".into(),
            cwd: "/tmp".into(),
            worktree_branch: None,
            permission_profile: profile,
            preassigned_session_id: None,
            trigger_seq: seq,
            trigger_source: MessageSource::Web,
            trigger_author_id: "zane".into(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-1".into(),
            force_rotate: false,
            streams_events: false,
        })
        .await
        .unwrap();
    outcome.run.expect("run should claim").id
}

async fn finish_run(store: &SqliteStore, run_id: &str) {
    store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run_id.into(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: None,
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await
        .unwrap();
}

fn claim_with(
    item_id: &str,
    agent_id: &str,
    actor: ActingSession,
    claim_session: Option<&str>,
    stale_claim_session: Option<&str>,
    force: bool,
) -> ClaimItem {
    ClaimItem {
        item_id: item_id.into(),
        agent_id: agent_id.into(),
        lease_secs: Some(600),
        note: None,
        force,
        claim_scope: None,
        claim_session: claim_session.map(ToString::to_string),
        actor: Some(actor),
        stale_claim_session: stale_claim_session.map(ToString::to_string),
    }
}

fn dispatched_run(agent_id: &str, run_id: &str) -> ActingSession {
    ActingSession {
        agent_id: agent_id.into(),
        dispatched: true,
        run_id: Some(run_id.into()),
        in_call: false,
    }
}

fn dispatched_no_run(agent_id: &str) -> ActingSession {
    ActingSession {
        agent_id: agent_id.into(),
        dispatched: true,
        run_id: None,
        in_call: false,
    }
}

fn interactive(agent_id: &str) -> ActingSession {
    ActingSession {
        agent_id: agent_id.into(),
        dispatched: false,
        run_id: None,
        in_call: false,
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn same_agent_different_dispatched_routes_cannot_double_claim() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let item_scope = format!("item:{}", task.id);

    let item_run_1 = start_run(
        &store,
        "opus-mac",
        "bridge",
        &item_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let thread_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        "thread:t1",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let other_proj_run = start_run(
        &store,
        "opus-mac",
        "other",
        &item_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let other_agent_run = start_run(
        &store,
        "neon-mac",
        "bridge",
        "channel:general",
        PermissionProfile::WorktreeEdit,
    )
    .await;

    let claimed = store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &item_run_1),
            None,
            None,
            false,
        ))
        .await
        .unwrap();
    assert_eq!(claimed.claim_scope.as_deref(), Some(item_scope.as_str()));

    // Thread session of the same agent (and case variant) is refused.
    let err = store
        .claim_item(claim_with(
            &task.id,
            "OPUS-MAC",
            dispatched_run("opus-mac", &thread_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        BridgeError::AlreadyClaimed { ref holder, ref holder_scope, .. }
            if holder == "opus-mac" && holder_scope.as_deref() == Some(item_scope.as_str())
    ));
    assert!(err.to_string().contains(&item_scope), "{err}");

    // Same scope in a different project is refused.
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "opus-mac",
                dispatched_run("opus-mac", &other_proj_run),
                None,
                None,
                false,
            ))
            .await,
        Err(BridgeError::AlreadyClaimed { .. })
    ));

    // A wrong-agent run_id cannot spoof the holding route.
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "opus-mac",
                dispatched_run("opus-mac", &other_agent_run),
                None,
                None,
                false,
            ))
            .await,
        Err(BridgeError::AlreadyClaimed { .. })
    ));

    // An interactive session is also refused while the route holds the lease.
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "opus-mac",
                interactive("opus-mac"),
                Some("mcp:interactive-1"),
                None,
                false,
            ))
            .await,
        Err(BridgeError::AlreadyClaimed { .. })
    ));

    // Turn 2 on the same route renews cleanly.
    finish_run(&store, &item_run_1).await;
    let item_run_2 = start_run(
        &store,
        "opus-mac",
        "bridge",
        &item_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let renewed = store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &item_run_2),
            None,
            None,
            false,
        ))
        .await
        .unwrap();
    assert_eq!(renewed.claim_scope.as_deref(), Some(item_scope.as_str()));

    // Force takeover switches claim_scope to the thread session.
    let taken = store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &thread_run),
            None,
            None,
            true,
        ))
        .await
        .unwrap();
    assert_eq!(taken.claim_scope.as_deref(), Some("thread:t1"));
}

#[tokio::test]
async fn active_item_edit_run_blocks_thread_and_interactive_claims_before_lease_exists() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let item_scope = format!("item:{}", task.id);

    // Mirrors Voice 1c: item session started at 06:11:02Z (no claim yet), thread tries at 06:11:16Z.
    let item_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        &item_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let thread_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        "thread:t1",
        PermissionProfile::WorktreeEdit,
    )
    .await;

    let err = store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &thread_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(err, BridgeError::Conflict(ref msg) if msg.contains(&item_scope)),
        "{err}"
    );

    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "opus-mac",
                interactive("opus-mac"),
                Some("mcp:s1"),
                None,
                false,
            ))
            .await,
        Err(BridgeError::Conflict(_))
    ));

    // The active item session itself claims cleanly.
    let claimed = store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &item_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap();
    assert_eq!(claimed.claim_scope.as_deref(), Some(item_scope.as_str()));
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn dispatched_without_run_id_infers_unique_edit_scope_and_guards_mcp_sessions() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let other_task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let item_scope = format!("item:{}", task.id);
    let other_scope = format!("item:{}", other_task.id);

    let item_run = start_run(
        &store,
        "neon-mac",
        "bridge",
        &item_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;
    // A concurrent read-only turn must NOT make the single editing turn ambiguous.
    let _review_run = start_run(
        &store,
        "neon-mac",
        "bridge",
        "pr:99",
        PermissionProfile::ReadReviewReply,
    )
    .await;

    let claimed = store
        .claim_item(claim_with(
            &task.id,
            "neon-mac",
            dispatched_no_run("neon-mac"),
            Some("mcp:sid-1"),
            None,
            false,
        ))
        .await
        .unwrap();
    assert_eq!(claimed.claim_scope.as_deref(), Some(item_scope.as_str()));

    // A second live MCP session is refused while sid-1 is still open.
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "neon-mac",
                dispatched_no_run("neon-mac"),
                Some("mcp:sid-2"),
                None,
                false,
            ))
            .await,
        Err(BridgeError::AlreadyClaimed { .. })
    ));

    // Closing sid-1 still blocks a uniquely active thread turn because claim_scope is item:<id>.
    finish_run(&store, &item_run).await;
    let thread_run = start_run(
        &store,
        "neon-mac",
        "bridge",
        "thread:t1",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "neon-mac",
                dispatched_no_run("neon-mac"),
                Some("mcp:sid-2"),
                Some("mcp:sid-1"),
                false,
            ))
            .await,
        Err(BridgeError::AlreadyClaimed { .. })
    ));

    // With two unrelated thread runs active (neither is item:<id>), still refused.
    let thread_run_2 = start_run(
        &store,
        "neon-mac",
        "bridge",
        "thread:t2",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "neon-mac",
                dispatched_no_run("neon-mac"),
                Some("mcp:sid-2"),
                Some("mcp:sid-1"),
                false,
            ))
            .await,
        Err(BridgeError::AlreadyClaimed { .. })
    ));
    finish_run(&store, &thread_run).await;
    finish_run(&store, &thread_run_2).await;

    // With item:<id> active alongside item:<other>, sid-2 can renew after sid-1 closed and
    // preserves claim_scope; sid-3 is then blocked while sid-2 is open.
    let _item_run_2 = start_run(
        &store,
        "neon-mac",
        "bridge",
        &item_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let _other_run = start_run(
        &store,
        "neon-mac",
        "bridge",
        &other_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let renewed = store
        .claim_item(claim_with(
            &task.id,
            "neon-mac",
            dispatched_no_run("neon-mac"),
            Some("mcp:sid-2"),
            Some("mcp:sid-1"),
            false,
        ))
        .await
        .unwrap();
    assert_eq!(renewed.claim_scope.as_deref(), Some(item_scope.as_str()));
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "neon-mac",
                dispatched_no_run("neon-mac"),
                Some("mcp:sid-3"),
                None,
                false,
            ))
            .await,
        Err(BridgeError::AlreadyClaimed { .. })
    ));
}

#[tokio::test]
async fn stale_claim_session_check_is_race_safe() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;

    // sid-1 claims, closes, sid-3 races in and claims before sid-2 commits.
    store
        .claim_item(claim_with(
            &task.id,
            "neon-mac",
            interactive("neon-mac"),
            Some("mcp:sid-1"),
            None,
            false,
        ))
        .await
        .unwrap();
    store
        .claim_item(claim_with(
            &task.id,
            "neon-mac",
            interactive("neon-mac"),
            Some("mcp:sid-3"),
            Some("mcp:sid-1"),
            false,
        ))
        .await
        .unwrap();
    let err = store
        .claim_item(claim_with(
            &task.id,
            "neon-mac",
            interactive("neon-mac"),
            Some("mcp:sid-2"),
            Some("mcp:sid-1"),
            false,
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        BridgeError::AlreadyClaimed { ref holder_scope, .. }
            if holder_scope.as_deref() == Some("another MCP session")
    ));
}

#[tokio::test]
async fn work_is_taken_blocks_item_turn_while_claiming_thread_is_editing() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let item_scope = format!("item:{}", task.id);

    let thread_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        "thread:t1",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &thread_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap();

    // Another agent in the same thread scope doesn't conflict with an unrelated item,
    // while starting item:<task.id> for any agent is held as work_busy.
    let trigger = post_msg(&store, "bridge", &item_scope).await;
    let outcome = store
        .claim_dispatch(ClaimDispatch {
            agent_id: "opus-mac".into(),
            project_slug: "bridge".into(),
            scope_key: item_scope.clone(),
            reply_channel: item_scope.clone(),
            runtime: "claude".into(),
            cwd: "/tmp".into(),
            worktree_branch: None,
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            trigger_seq: trigger,
            trigger_source: MessageSource::Web,
            trigger_author_id: "zane".into(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-1".into(),
            force_rotate: false,
            streams_events: false,
        })
        .await
        .unwrap();
    assert_eq!(outcome.reason.as_deref(), Some(WORK_BUSY_CLAIM_REASON));

    // Once thread:t1 finishes its turn, work_is_taken no longer blocks item:<task.id>
    // (the claim lease itself is still enforced on bridge_claim).
    finish_run(&store, &thread_run).await;
    let _neon_thread_run = start_run(
        &store,
        "neon-mac",
        "bridge",
        "thread:t1",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let item_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        &item_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "opus-mac",
                dispatched_run("opus-mac", &item_run),
                None,
                None,
                false,
            ))
            .await,
        Err(BridgeError::AlreadyClaimed {
            ref holder_scope,
            ..
        }) if holder_scope.as_deref() == Some("thread:t1")
    ));
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn unblocked_wakeup_skips_ping_only_when_assignee_is_actively_editing() {
    let store = setup_store().await;

    // 1. Dependent actively being edited in its claiming thread scope -> status unblocks, no ping.
    let b1 = make_item(&store, "bridge", ItemStatus::InProgress, Vec::new()).await;
    let d1 = make_item(&store, "bridge", ItemStatus::Blocked, vec![b1.id.clone()]).await;
    let thread_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        "thread:build-d1",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    store
        .claim_item(claim_with(
            &d1.id,
            "opus-mac",
            dispatched_run("opus-mac", &thread_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap();
    store
        .update_item(
            &d1.id,
            UpdateItem {
                status: Some(ItemStatus::Blocked),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .update_item(
            &b1.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.get_item(&d1.id).await.unwrap().unwrap().status,
        ItemStatus::Ready
    );
    let msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".into()),
            channel: Some(format!("item:{}", d1.id)),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        msgs.len(),
        1,
        "Blocked -> Ready transition must still post [Unblocked] ping"
    );

    // 1b. Dependent already InProgress (not Blocked) while actively editing in its claiming scope
    //     -> duplicate [Unblocked] ping IS skipped.
    let b1b = make_item(&store, "bridge", ItemStatus::InProgress, Vec::new()).await;
    let d1b = make_item(
        &store,
        "bridge",
        ItemStatus::InProgress,
        vec![b1b.id.clone()],
    )
    .await;
    store
        .claim_item(claim_with(
            &d1b.id,
            "opus-mac",
            dispatched_run("opus-mac", &thread_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap();
    store
        .update_item(
            &b1b.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".into()),
            channel: Some(format!("item:{}", d1b.id)),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        msgs.is_empty(),
        "expected duplicate wakeup skipped for InProgress active edit, got {msgs:?}"
    );

    // 2. Dependent claimed by an idle assignee -> ping IS posted.
    let b2 = make_item(&store, "bridge", ItemStatus::InProgress, Vec::new()).await;
    let d2 = make_item(
        &store,
        "bridge",
        ItemStatus::InProgress,
        vec![b2.id.clone()],
    )
    .await;
    finish_run(&store, &thread_run).await;
    let idle_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        "thread:idle-d2",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    store
        .claim_item(claim_with(
            &d2.id,
            "opus-mac",
            dispatched_run("opus-mac", &idle_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap();
    finish_run(&store, &idle_run).await;
    store
        .update_item(
            &b2.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".into()),
            channel: Some(format!("item:{}", d2.id)),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(msgs.len(), 1);

    // 3. Dependent claimed with an expired lease while thread runs -> ping IS posted.
    let b3 = make_item(&store, "bridge", ItemStatus::InProgress, Vec::new()).await;
    let d3 = make_item(
        &store,
        "bridge",
        ItemStatus::InProgress,
        vec![b3.id.clone()],
    )
    .await;
    let live_thread = start_run(
        &store,
        "opus-mac",
        "bridge",
        "thread:expired-d3",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let mut expired_claim = claim_with(
        &d3.id,
        "opus-mac",
        dispatched_run("opus-mac", &live_thread),
        None,
        None,
        false,
    );
    expired_claim.lease_secs = Some(0);
    store.claim_item(expired_claim).await.unwrap();
    store
        .update_item(
            &b3.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".into()),
            channel: Some(format!("item:{}", d3.id)),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(msgs.len(), 1);

    // 4. Assignee only running read_review_reply on item:<d4> -> ping IS posted.
    let b4 = make_item(&store, "bridge", ItemStatus::InProgress, Vec::new()).await;
    let d4 = make_item(
        &store,
        "bridge",
        ItemStatus::InProgress,
        vec![b4.id.clone()],
    )
    .await;
    let ro_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        &format!("item:{}", d4.id),
        PermissionProfile::ReadReviewReply,
    )
    .await;
    store
        .claim_item(claim_with(
            &d4.id,
            "opus-mac",
            dispatched_run("opus-mac", &ro_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap();
    store
        .update_item(
            &b4.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".into()),
            channel: Some(format!("item:{}", d4.id)),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(msgs.len(), 1);
}

#[tokio::test]
async fn work_queue_handout_binds_item_scope_and_clears_on_close() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let item_scope = format!("item:{}", task.id);
    let stop_at = rfc3339_after_secs(3600).unwrap();
    let shift = store
        .start_work_queue_shift("bridge", &stop_at, "zane")
        .await
        .unwrap();

    let handout = store
        .hand_out_task(HandOutTask {
            shift_id: shift.id,
            item_id: task.id.clone(),
            agent_id: "opus-mac".into(),
            lease_secs: 3600,
            allow_milestone_auto_drive: false,
            allow_goal_auto_drive: false,
        })
        .await
        .unwrap()
        .expect("handout");
    let after_handout = store.get_item(&task.id).await.unwrap().unwrap();
    assert_eq!(
        after_handout.claim_scope.as_deref(),
        Some(item_scope.as_str())
    );

    let thread_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        "thread:t1",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "opus-mac",
                dispatched_run("opus-mac", &thread_run),
                None,
                None,
                false,
            ))
            .await,
        Err(BridgeError::AlreadyClaimed {
            ref holder_scope,
            ..
        }) if holder_scope.as_deref() == Some(item_scope.as_str())
    ));

    let item_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        &item_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let renewed = store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &item_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap();
    assert_eq!(renewed.claim_scope.as_deref(), Some(item_scope.as_str()));

    store
        .close_work_queue_handout(CloseHandout {
            id: handout.id,
            state: HandoutState::Returned,
            note: Some("returned".into()),
            release: true,
        })
        .await
        .unwrap();
    let released = store.get_item(&task.id).await.unwrap().unwrap();
    assert!(released.claim_scope.is_none());
    assert!(store.item_claim_session(&task.id).await.unwrap().is_none());
}

#[tokio::test]
async fn cross_project_claim_renews_and_omits_claim_scope() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let other_run = start_run(
        &store,
        "opus-mac",
        "other",
        "thread:x",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let bridge_same_scope_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        "thread:x",
        PermissionProfile::WorktreeEdit,
    )
    .await;

    let claimed = store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &other_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap();
    assert!(
        claimed.claim_scope.is_none(),
        "cross-project route scope must not leak into item's project claim_scope"
    );

    // Same cross-project route renews cleanly.
    let renewed = store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &other_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap();
    assert!(renewed.claim_scope.is_none());

    // A same-named scope in the item's own project is refused with the owning project prefix.
    let err = store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &bridge_same_scope_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            BridgeError::AlreadyClaimed {
                ref holder_scope,
                ..
            } if holder_scope.as_deref() == Some("other/thread:x")
        ),
        "{err}"
    );
}

#[tokio::test]
async fn confirmed_renewal_succeeds_during_other_agents_item_edit_run() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let item_scope = format!("item:{}", task.id);

    store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            interactive("opus-mac"),
            Some("mcp:s1"),
            None,
            false,
        ))
        .await
        .unwrap();

    let _neon_run = start_run(
        &store,
        "neon-mac",
        "bridge",
        &item_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;

    // Live lease holder renews cleanly even while another agent has a worktree_edit turn on item.
    let renewed = store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            interactive("opus-mac"),
            Some("mcp:s1"),
            None,
            false,
        ))
        .await
        .unwrap();
    assert_eq!(renewed.assignee_id.as_deref(), Some("opus-mac"));

    // Sibling live session is still refused.
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "opus-mac",
                interactive("opus-mac"),
                Some("mcp:s2"),
                None,
                false,
            ))
            .await,
        Err(BridgeError::AlreadyClaimed { .. })
    ));

    // A takeover of a closed MCP session is still blocked by neon-mac's active item edit turn.
    assert!(matches!(
        store
            .claim_item(claim_with(
                &task.id,
                "opus-mac",
                interactive("opus-mac"),
                Some("mcp:s2"),
                Some("mcp:s1"),
                false,
            ))
            .await,
        Err(BridgeError::Conflict(_))
    ));
}

#[tokio::test]
async fn channel_claim_does_not_hold_unrelated_channel_turns() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let item_scope = format!("item:{}", task.id);

    let channel_run = start_run(
        &store,
        "opus-mac",
        "bridge",
        "channel:general",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &channel_run),
            None,
            None,
            false,
        ))
        .await
        .unwrap();

    // While channel:general is actively running, starting item:<id> is still held as work_busy.
    let item_trigger = post_msg(&store, "bridge", &item_scope).await;
    let blocked = store
        .claim_dispatch(ClaimDispatch {
            agent_id: "neon-mac".into(),
            project_slug: "bridge".into(),
            scope_key: item_scope.clone(),
            reply_channel: item_scope.clone(),
            runtime: "agy".into(),
            cwd: "/tmp".into(),
            worktree_branch: None,
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            trigger_seq: item_trigger,
            trigger_source: MessageSource::Web,
            trigger_author_id: "zane".into(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-1".into(),
            force_rotate: false,
            streams_events: false,
        })
        .await
        .unwrap();
    assert_eq!(blocked.reason.as_deref(), Some(WORK_BUSY_CLAIM_REASON));

    // Once channel:general finishes and neon-mac edits item:<id>, unrelated #general turns run.
    finish_run(&store, &channel_run).await;
    let _neon_item_run = start_run(
        &store,
        "neon-mac",
        "bridge",
        &item_scope,
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let ch_trigger = post_msg(&store, "bridge", "general").await;
    let allowed = store
        .claim_dispatch(ClaimDispatch {
            agent_id: "opus-mac".into(),
            project_slug: "bridge".into(),
            scope_key: "channel:general".into(),
            reply_channel: "general".into(),
            runtime: "claude".into(),
            cwd: "/tmp".into(),
            worktree_branch: None,
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            trigger_seq: ch_trigger,
            trigger_source: MessageSource::Web,
            trigger_author_id: "zane".into(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-1".into(),
            force_rotate: false,
            streams_events: false,
        })
        .await
        .unwrap();
    assert!(
        allowed.run.is_some(),
        "expected unrelated channel turn to start, got {allowed:?}"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn sibling_session_cannot_release_live_lease_without_force() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let run_a = start_run(
        &store,
        "opus-mac",
        "bridge",
        "thread:a",
        PermissionProfile::WorktreeEdit,
    )
    .await;
    let run_b = start_run(
        &store,
        "opus-mac",
        "bridge",
        "thread:b",
        PermissionProfile::WorktreeEdit,
    )
    .await;

    store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            dispatched_run("opus-mac", &run_a),
            None,
            None,
            false,
        ))
        .await
        .unwrap();

    // Sibling route cannot release without force.
    assert!(matches!(
        store
            .release_item(ReleaseItem {
                item_id: task.id.clone(),
                agent_id: "opus-mac".into(),
                next_status: None,
                force: false,
                actor: Some(dispatched_run("opus-mac", &run_b)),
                claim_session: None,
                stale_claim_session: None,
            })
            .await,
        Err(BridgeError::Forbidden)
    ));

    // Holding route releases cleanly.
    store
        .release_item(ReleaseItem {
            item_id: task.id.clone(),
            agent_id: "opus-mac".into(),
            next_status: Some(ItemStatus::Ready),
            force: false,
            actor: Some(dispatched_run("opus-mac", &run_a)),
            claim_session: None,
            stale_claim_session: None,
        })
        .await
        .unwrap();

    // Interactive mcp:s2 cannot release mcp:s1's live lease without force.
    store
        .claim_item(claim_with(
            &task.id,
            "opus-mac",
            interactive("opus-mac"),
            Some("mcp:s1"),
            None,
            false,
        ))
        .await
        .unwrap();
    assert!(matches!(
        store
            .release_item(ReleaseItem {
                item_id: task.id.clone(),
                agent_id: "opus-mac".into(),
                next_status: None,
                force: false,
                actor: Some(interactive("opus-mac")),
                claim_session: Some("mcp:s2".into()),
                stale_claim_session: None,
            })
            .await,
        Err(BridgeError::Forbidden)
    ));

    // Force release succeeds even from a sibling session.
    store
        .release_item(ReleaseItem {
            item_id: task.id.clone(),
            agent_id: "opus-mac".into(),
            next_status: Some(ItemStatus::Ready),
            force: true,
            actor: Some(interactive("opus-mac")),
            claim_session: Some("mcp:s2".into()),
            stale_claim_session: None,
        })
        .await
        .unwrap();
    assert!(
        store
            .get_item(&task.id)
            .await
            .unwrap()
            .unwrap()
            .assignee_id
            .is_none()
    );
}

#[tokio::test]
async fn release_without_actor_succeeds_on_scoped_work_queue_handout() {
    let store = setup_store().await;
    let task = make_item(&store, "bridge", ItemStatus::Ready, Vec::new()).await;
    let stop_at = rfc3339_after_secs(3600).unwrap();
    let shift = store
        .start_work_queue_shift("bridge", &stop_at, "zane")
        .await
        .unwrap();
    store
        .hand_out_task(HandOutTask {
            shift_id: shift.id,
            item_id: task.id.clone(),
            agent_id: "opus-mac".into(),
            lease_secs: 3600,
            allow_milestone_auto_drive: false,
            allow_goal_auto_drive: false,
        })
        .await
        .unwrap()
        .expect("handout");

    // Store-level release with actor: None (like work_queue_e2e_tests) still succeeds.
    let released = store
        .release_item(ReleaseItem {
            item_id: task.id.clone(),
            agent_id: "opus-mac".into(),
            next_status: Some(ItemStatus::Ready),
            force: false,
            actor: None,
            claim_session: None,
            stale_claim_session: None,
        })
        .await
        .unwrap();
    assert_eq!(released.status, ItemStatus::Ready);
    assert!(released.assignee_id.is_none());
    assert!(released.claim_scope.is_none());
}
