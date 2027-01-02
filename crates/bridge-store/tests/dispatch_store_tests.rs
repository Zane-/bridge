//! Integration tests for auto-routing dispatcher store primitives:
//! record-first atomic claims, dedup, pause control, route lifecycle, stale recovery, and waiters.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    AgentRole, ApprovalKind, ApprovalOptionInput, BridgeError, BridgeStore, ClaimDispatch,
    ClaimItem, CompleteDispatchRun, CreateApproval, CreateItem, DispatchRouteFilter,
    DispatchRunState, HubEvent, ItemKind, ItemStatus, MessageSource, PermissionProfile,
    PostMessage, Priority, SessionState, UpdateDispatchRunWorkspace,
};
use bridge_store::SqliteStore;

fn sample_claim(
    agent_id: &str,
    scope_key: &str,
    trigger_seq: i64,
    worker_id: &str,
) -> ClaimDispatch {
    ClaimDispatch {
        agent_id: agent_id.to_string(),
        project_slug: "bridge".to_string(),
        scope_key: scope_key.to_string(),
        reply_channel: "thread:abc".to_string(),
        runtime: "claude".to_string(),
        cwd: "/workspace/bridge".to_string(),
        worktree_branch: None,
        permission_profile: PermissionProfile::ReadReviewReply,
        preassigned_session_id: Some("sess-initial-1".to_string()),
        trigger_seq,
        trigger_source: MessageSource::Web,
        trigger_author_id: "zane".to_string(),
        trigger_author_role: Some(AgentRole::Admin),
        coalesced_seqs: Vec::new(),
        worker_id: worker_id.to_string(),
        force_rotate: false,
        streams_events: false,
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn record_first_claim_dedups_blocks_busy_and_honors_pause() {
    let store = SqliteStore::open_in_memory().expect("open memory store");
    let mut rx = store.subscribe();

    // Global pause defaults to false.
    let ctrl = store.get_dispatch_control().await.expect("get control");
    assert!(!ctrl.paused);

    // 1. First claim acquires route in Working state and persists pre-assigned session_id.
    let outcome = store
        .claim_dispatch(sample_claim("opus-mac", "thread:abc", 42, "worker-1"))
        .await
        .expect("claim 1");
    assert!(outcome.claimed);
    let route = outcome.route.expect("route");
    let run = outcome.run.expect("run");
    assert_eq!(route.state, SessionState::Working);
    assert_eq!(route.session_id, "sess-initial-1");
    assert_eq!(route.turn_count, 0);
    assert_eq!(run.state, DispatchRunState::Claimed);
    assert_eq!(run.trigger_seq, 42);
    assert_eq!(run.worktree_branch, None);

    // Emits SessionUpdated event.
    let ev = rx.try_recv().expect("session updated event");
    assert!(
        matches!(ev, HubEvent::SessionUpdated(r) if r.id == route.id && r.state == SessionState::Working)
    );

    // 2. Duplicate (agent_id, trigger_seq) is rejected atomically.
    let dup = store
        .claim_dispatch(sample_claim("opus-mac", "thread:abc", 42, "worker-2"))
        .await
        .expect("dup claim");
    assert!(!dup.claimed);
    assert_eq!(dup.reason.as_deref(), Some("already_claimed"));

    // 3. Different trigger_seq on same busy route is rejected with route_working.
    let busy = store
        .claim_dispatch(sample_claim("opus-mac", "thread:abc", 43, "worker-2"))
        .await
        .expect("busy claim");
    assert!(!busy.claimed);
    assert_eq!(busy.reason.as_deref(), Some("route_working"));

    // 4. Non-owning agent cannot complete another agent's run when expected_agent_id is set.
    let err = store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run.id.clone(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(42),
            human_triggered: true,
            summary: Some("hijack".to_string()),
            error: None,
            expected_agent_id: Some("neon-mac".to_string()),
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await
        .expect_err("wrong agent must be forbidden");
    assert!(matches!(err, BridgeError::Forbidden));

    // 5. Owning agent completes the run: increments turn_count, clears bounce count on human turn.
    let (done_run, done_route) = store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run.id.clone(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: Some("sess-confirmed-1".to_string()),
            clear_session_id: false,
            last_dispatched_seq: Some(42),
            human_triggered: true,
            summary: Some("replied".to_string()),
            error: None,
            expected_agent_id: Some("opus-mac".to_string()),
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await
        .expect("complete run");
    assert_eq!(done_run.state, DispatchRunState::Succeeded);
    assert_eq!(done_route.state, SessionState::Idle);
    assert_eq!(done_route.session_id, "sess-confirmed-1");
    assert_eq!(done_route.turn_count, 1);
    assert_eq!(done_route.consecutive_agent_turns, 0);
    assert_eq!(done_route.last_dispatched_seq, 42);

    // 6. Agent-triggered follow-up increments consecutive_agent_turns and preserves session_id.
    let claim2 = store
        .claim_dispatch(sample_claim("opus-mac", "thread:abc", 43, "worker-1"))
        .await
        .expect("claim 2");
    assert!(claim2.claimed);
    let run2 = claim2.run.expect("run 2");
    assert_eq!(
        claim2.route.expect("route 2").session_id,
        "sess-confirmed-1"
    );

    let (_, route2) = store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run2.id,
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::NeedsInput,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(43),
            human_triggered: false,
            summary: None,
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await
        .expect("complete run 2");
    assert_eq!(route2.state, SessionState::NeedsInput);
    assert_eq!(route2.turn_count, 2);
    assert_eq!(route2.consecutive_agent_turns, 1);

    // 7. Global pause blocks new claims immediately.
    let paused = store
        .set_dispatch_paused(true, "zane")
        .await
        .expect("pause");
    assert!(paused.paused);
    assert_eq!(paused.updated_by.as_deref(), Some("zane"));

    let blocked = store
        .claim_dispatch(sample_claim("opus-mac", "thread:abc", 44, "worker-1"))
        .await
        .expect("paused claim");
    assert!(!blocked.claimed);
    assert_eq!(blocked.reason.as_deref(), Some("paused"));
}

#[tokio::test]
async fn a_repeated_completion_report_changes_nothing() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let run = store
        .claim_dispatch(sample_claim("opus-mac", "thread:abc", 42, "worker-1"))
        .await
        .expect("claim")
        .run
        .expect("run");
    let report = CompleteDispatchRun {
        run_id: run.id,
        run_state: DispatchRunState::Succeeded,
        session_state: SessionState::Idle,
        session_id: Some("sess-1".to_string()),
        clear_session_id: false,
        last_dispatched_seq: Some(42),
        human_triggered: false,
        summary: Some("replied".to_string()),
        error: None,
        expected_agent_id: None,
        expected_worker_id: None,
        worktree_branch: None,
        usage: None,
    };
    let first = store
        .complete_dispatch_run(report.clone())
        .await
        .expect("complete run");
    let again = store
        .complete_dispatch_run(report)
        .await
        .expect("repeat report");
    assert_eq!(first, again);
    assert_eq!(again.1.turn_count, 1);
    assert_eq!(again.1.consecutive_agent_turns, 1);
    assert_eq!(again.0.event_count, 1);
}

#[tokio::test]
async fn force_rotate_reset_retire_stale_and_daily_count() {
    let store = SqliteStore::open_in_memory().expect("open store");

    // Claim for opus-mac (worker-old) and neon-mac (worker-new).
    let c_opus = store
        .claim_dispatch(sample_claim("opus-mac", "pr:1548", 10, "worker-old"))
        .await
        .expect("opus claim");
    let r_opus = c_opus.route.expect("opus route");
    let c_neon = store
        .claim_dispatch(sample_claim("neon-mac", "pr:1548", 11, "worker-new"))
        .await
        .expect("neon claim");
    let r_neon = c_neon.route.expect("neon route");

    // Retire stale runs excluding worker-new: retires opus-mac only, leaves neon-mac Working.
    let retired = store
        .retire_stale_dispatch_runs(Some("worker-new"), None)
        .await
        .expect("retire stale");
    assert_eq!(retired, 1);

    let opus_after = store
        .get_session_route(&r_opus.id)
        .await
        .expect("get opus route")
        .expect("opus route exists");
    assert_eq!(opus_after.state, SessionState::Idle);
    assert!(
        opus_after
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("retired")
    );

    let neon_after = store
        .get_session_route(&r_neon.id)
        .await
        .expect("get neon route")
        .expect("neon route exists");
    assert_eq!(neon_after.state, SessionState::Working);

    // Retired runs are excluded from count_daily_dispatch_runs.
    let opus_daily = store
        .count_daily_dispatch_runs("opus-mac", "2020-01-01T00:00:00.000Z")
        .await
        .expect("daily count opus");
    assert_eq!(opus_daily, 0);
    let neon_daily = store
        .count_daily_dispatch_runs("neon-mac", "2020-01-01T00:00:00.000Z")
        .await
        .expect("daily count neon");
    assert_eq!(neon_daily, 1);

    // Force-rotate replaces session_id and resets turn_count.
    let mut rot_claim = sample_claim("opus-mac", "pr:1548", 12, "worker-new");
    rot_claim.preassigned_session_id = Some("sess-rotated-2".to_string());
    rot_claim.force_rotate = true;
    let c_rot = store.claim_dispatch(rot_claim).await.expect("rotate claim");
    assert!(c_rot.claimed);
    let rot_route = c_rot.route.expect("rotated route");
    assert_eq!(rot_route.session_id, "sess-rotated-2");
    assert!(rot_route.reset_at.is_some());

    // Explicit reset clears session_id and returns to Idle.
    let reset = store
        .reset_session_route(&rot_route.id)
        .await
        .expect("reset route");
    assert_eq!(reset.session_id, "");
    assert_eq!(reset.state, SessionState::Idle);
    assert_eq!(reset.turn_count, 0);

    let filtered = store
        .list_session_routes(DispatchRouteFilter {
            project_slug: Some("bridge".to_string()),
            agent_id: Some("opus-mac".to_string()),
            scope_key: None,
        })
        .await
        .expect("list routes");
    assert_eq!(filtered.len(), 1);
}

#[tokio::test]
async fn active_waiters_respect_grace_window_and_immediate_release() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let w1 = store
        .register_waiter("neon-mac", Some("penny"), None)
        .expect("register waiter 1");
    let w2 = store
        .register_waiter("opus-mac", None, None)
        .expect("register waiter 2");

    let all = store.list_active_waiters(None).await.expect("list all");
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|w| w.active));

    // Release w1 with 120s grace: still visible as active=false inside grace window.
    store.release_waiter(&w1, 120);
    let neon_waiters = store
        .list_active_waiters(Some("neon-mac"))
        .await
        .expect("list neon");
    assert_eq!(neon_waiters.len(), 1);
    assert!(!neon_waiters[0].active);

    // Release w2 with 0s grace: evicted immediately.
    store.release_waiter(&w2, 0);
    let opus_waiters = store
        .list_active_waiters(Some("opus-mac"))
        .await
        .expect("list opus");
    assert_eq!(opus_waiters.len(), 0);
}

#[tokio::test]
async fn dispatch_runs_record_immutable_worktree_branch_across_route_rotation() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let mut claim1 = sample_claim("opus-mac", "thread:rot", 101, "worker-1");
    claim1.worktree_branch = Some("bridge/opus-mac/thread-rot".to_string());
    let out1 = store.claim_dispatch(claim1).await.expect("claim 1");
    let run1 = out1.run.expect("run 1");
    assert_eq!(
        run1.worktree_branch.as_deref(),
        Some("bridge/opus-mac/thread-rot")
    );
    store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run1.id.clone(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(101),
            human_triggered: true,
            summary: None,
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await
        .expect("complete run 1");

    // Second turn claims under the old branch, rotates post-claim, and records the final rotated
    // branch on completion without overwriting run 1's immutable branch.
    let mut claim2 = sample_claim("opus-mac", "thread:rot", 102, "worker-1");
    claim2.worktree_branch = Some("bridge/opus-mac/thread-rot".to_string());
    let out2 = store.claim_dispatch(claim2).await.expect("claim 2");
    let run2 = out2.run.expect("run 2");
    let (done_run2, done_route2) = store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run2.id.clone(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(102),
            human_triggered: true,
            summary: None,
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: Some("bridge/opus-mac/thread-rot-r2".to_string()),
            usage: None,
        })
        .await
        .expect("complete run 2");
    assert_eq!(
        done_run2.worktree_branch.as_deref(),
        Some("bridge/opus-mac/thread-rot-r2")
    );
    assert_eq!(
        done_route2.worktree_branch.as_deref(),
        Some("bridge/opus-mac/thread-rot-r2")
    );

    // Reloading run1 still reports run1's original branch, not the route's new branch.
    let history = store
        .list_dispatch_runs(Some("bridge"), Some("opus-mac"), 10)
        .await
        .expect("list runs");
    let reloaded_1 = history.iter().find(|r| r.id == run1.id).expect("find run1");
    let reloaded_2 = history.iter().find(|r| r.id == run2.id).expect("find run2");
    assert_eq!(
        reloaded_1.worktree_branch.as_deref(),
        Some("bridge/opus-mac/thread-rot")
    );
    assert_eq!(
        reloaded_2.worktree_branch.as_deref(),
        Some("bridge/opus-mac/thread-rot-r2")
    );
}

#[tokio::test]
async fn update_dispatch_run_workspace_syncs_rotation_and_setup_fallback_before_completion() {
    let store = SqliteStore::open_in_memory().expect("open store");

    // 1. Claim under old merged branch, then rotate mid-turn via update_dispatch_run_workspace.
    let mut claim1 = sample_claim("opus-mac", "channel:general", 201, "worker-1");
    claim1.permission_profile = PermissionProfile::WorktreeEdit;
    claim1.cwd = "/tmp/wt/bridge/opus-mac/ch-general".to_string();
    claim1.worktree_branch = Some("bridge/opus-mac/ch-general".to_string());
    claim1.preassigned_session_id = Some("sess-initial".to_string());
    let out1 = store.claim_dispatch(claim1).await.expect("claim 1");
    let run1 = out1.run.expect("run 1");

    // Cross-agent workspace update is forbidden.
    let err = store
        .update_dispatch_run_workspace(UpdateDispatchRunWorkspace {
            run_id: run1.id.clone(),
            cwd: "/tmp/wt/bridge/opus-mac/ch-general".to_string(),
            worktree_branch: Some("bridge/opus-mac/ch-general-r2".to_string()),
            permission_profile: PermissionProfile::WorktreeEdit,
            clear_session_id: false,
            session_id: None,
            expected_agent_id: Some("neon-mac".to_string()),
            expected_worker_id: None,
        })
        .await
        .expect_err("other agent must be forbidden");
    assert!(matches!(err, BridgeError::Forbidden));

    // Owning agent updates rotated branch immediately before driver starts.
    let (live_run, live_route) = store
        .update_dispatch_run_workspace(UpdateDispatchRunWorkspace {
            run_id: run1.id.clone(),
            cwd: "/tmp/wt/bridge/opus-mac/ch-general".to_string(),
            worktree_branch: Some("bridge/opus-mac/ch-general-r2".to_string()),
            permission_profile: PermissionProfile::WorktreeEdit,
            clear_session_id: false,
            session_id: None,
            expected_agent_id: Some("opus-mac".to_string()),
            expected_worker_id: None,
        })
        .await
        .expect("update rotated workspace");
    assert_eq!(
        live_run.worktree_branch.as_deref(),
        Some("bridge/opus-mac/ch-general-r2")
    );
    assert_eq!(
        live_route.worktree_branch.as_deref(),
        Some("bridge/opus-mac/ch-general-r2")
    );
    assert_eq!(live_route.session_id, "sess-initial");

    // 2. Now simulate worktree setup failure falling back to base checkout in ReadReviewReply:
    //    both run and route reflect base cwd, ReadReviewReply, branch=None, and fresh session_id.
    let (fb_run, fb_route) = store
        .update_dispatch_run_workspace(UpdateDispatchRunWorkspace {
            run_id: run1.id.clone(),
            cwd: "/tmp/base-repo".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            clear_session_id: true,
            session_id: Some("sess-fallback-fresh".to_string()),
            expected_agent_id: Some("opus-mac".to_string()),
            expected_worker_id: None,
        })
        .await
        .expect("update fallback workspace");
    assert_eq!(
        fb_run.permission_profile,
        PermissionProfile::ReadReviewReply
    );
    assert_eq!(fb_run.worktree_branch, None);
    assert_eq!(fb_route.cwd, "/tmp/base-repo");
    assert_eq!(
        fb_route.permission_profile,
        PermissionProfile::ReadReviewReply
    );
    assert_eq!(fb_route.worktree_branch, None);
    assert_eq!(fb_route.session_id, "sess-fallback-fresh");
}

#[tokio::test]
async fn a_turn_cut_off_by_a_restart_can_be_claimed_once_more() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let claim = |worker: &str| {
        let mut claim = sample_claim("opus-mac", "pr:7", 10, worker);
        // The note needs a channel that exists, and `thread:abc` has no thread behind it.
        claim.reply_channel = "reviews".to_string();
        claim
    };
    let first = store.claim_dispatch(claim("w1")).await.expect("claim");
    let first = first.run.expect("run");
    let refused = store.claim_dispatch(claim("w2")).await.expect("claim");
    assert!(!refused.claimed, "its turn is still running");

    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire");
    let again = store.claim_dispatch(claim("w2")).await.expect("claim");
    assert!(again.claimed);
    let run = again.run.expect("run");
    assert_eq!(run.id, first.id, "the same run is reopened");
    assert_eq!(run.state, DispatchRunState::Claimed);
    assert_eq!(run.worker_id, "w2");
    assert_eq!((run.error, run.finished_at), (None, None));
    assert_eq!(again.route.expect("route").state, SessionState::Working);

    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire");
    assert!(
        cut_off_notes(&store).await.is_empty(),
        "nothing was dropped"
    );
    let third = store.claim_dispatch(claim("w3")).await.expect("claim");
    assert!(!third.claimed);
    assert_eq!(third.reason.as_deref(), Some("already_claimed"));
    // Redelivering the message again says nothing new.
    store.claim_dispatch(claim("w4")).await.expect("claim");

    let notes = cut_off_notes(&store).await;
    assert_eq!(notes.len(), 1, "{notes:?}");
    let note = &notes[0];
    assert_eq!(note.channel, claim("w1").reply_channel);
    assert_eq!(
        note.external_ref,
        Some(format!("restart-drop:{}", first.id))
    );
    assert_eq!(note.source, MessageSource::System);
    assert!(note.mentions.is_empty(), "it must start nobody");
    assert!(note.body.contains("opus-mac"), "{}", note.body);
    assert!(note.body.contains("a second time"), "{}", note.body);
}

#[tokio::test]
async fn a_turn_held_by_a_usage_limit_is_not_reported_as_cut_off_by_a_restart() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut claim = sample_claim("opus-mac", "pr:7", 10, "w1");
    claim.reply_channel = "reviews".to_string();
    let first = store.claim_dispatch(claim.clone()).await.expect("claim");
    let run = first.run.expect("run");
    let (held, _) = store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run.id.clone(),
            run_state: DispatchRunState::Retired,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: None,
            error: Some("usage limit reached (five_hour), resets at 2027-01-01T00:00:00Z".into()),
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await
        .expect("hold");
    assert_eq!(held.state, DispatchRunState::Retired);

    // A post still in flight when the limit ended the turn keeps it from running again. It takes
    // eleven to get a sequence number above the trigger's.
    for _ in 0..11 {
        store
            .post_session_message(
                PostMessage {
                    project_slug: "bridge".to_string(),
                    channel: "reviews".to_string(),
                    author_id: "opus-mac".to_string(),
                    author_display: None,
                    author_role: Some(AgentRole::Agent),
                    body: "Still looking.".to_string(),
                    mentions: vec![],
                    source: MessageSource::Mcp,
                    external_ref: None,
                },
                &run.id,
            )
            .await
            .expect("late post");
    }
    let again = store.claim_dispatch(claim).await.expect("claim");
    assert_eq!(again.reason.as_deref(), Some("already_claimed"));
    let notes = cut_off_notes(&store).await;
    assert!(notes.is_empty(), "{notes:?}");
}

async fn cut_off_notes(store: &SqliteStore) -> Vec<bridge_core::Message> {
    let mut messages = store
        .read_messages(bridge_core::ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            ..bridge_core::ReadMessagesFilter::default()
        })
        .await
        .expect("read messages");
    messages.retain(|m| m.body.starts_with("[Turn cut off]"));
    messages
}

#[tokio::test]
async fn a_cut_off_turn_that_failed_was_cancelled_or_was_overtaken_is_not_claimed_again() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let claim = |scope: &str, seq| sample_claim("opus-mac", scope, seq, "w1");

    let run = store.claim_dispatch(claim("pr:1", 1)).await.expect("claim");
    store
        .request_run_cancel(&run.run.expect("run").id, "zane")
        .await
        .expect("cancel");
    store.claim_dispatch(claim("pr:2", 2)).await.expect("claim");
    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire");
    let newer = store.claim_dispatch(claim("pr:2", 3)).await.expect("claim");
    assert!(newer.claimed);
    store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: newer.run.expect("run").id,
            run_state: DispatchRunState::Failed,
            session_state: SessionState::Failed,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: None,
            error: Some("boom".to_string()),
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await
        .expect("complete");

    for (scope, seq) in [("pr:1", 1), ("pr:2", 2), ("pr:2", 3)] {
        let again = store
            .claim_dispatch(claim(scope, seq))
            .await
            .expect("claim");
        assert_eq!(again.reason.as_deref(), Some("already_claimed"), "{seq}");
    }
    // Cancelled, failed by itself, or since picked up: nobody has to step in.
    let notes = cut_off_notes(&store).await;
    assert!(notes.is_empty(), "{notes:?}");
}

#[tokio::test]
async fn a_cut_off_turn_that_posted_is_not_claimed_again() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let post = |channel: &str| PostMessage {
        project_slug: "bridge".to_string(),
        channel: channel.to_string(),
        author_id: "opus-mac".to_string(),
        author_display: None,
        author_role: Some(AgentRole::Agent),
        body: "Here is my answer.".to_string(),
        mentions: vec![],
        source: MessageSource::Mcp,
        external_ref: None,
    };
    let mut elsewhere = sample_claim("opus-mac", "pr:2", 2, "w1");
    elsewhere.reply_channel = "reviews".to_string();
    // Each message's sequence is above both triggers.
    for _ in 0..3 {
        let mut filler = post("general");
        filler.author_id = "zane".to_string();
        store.post_message(filler).await.expect("post");
    }
    store
        .claim_dispatch(sample_claim("opus-mac", "pr:1", 1, "w1"))
        .await
        .expect("claim");
    store
        .claim_dispatch(elsewhere.clone())
        .await
        .expect("claim");
    store.post_message(post("reviews")).await.expect("post");
    for not_the_agent in ["thread_op:t1", "bounce-cap:r:1:1"] {
        let mut note = post("general");
        note.external_ref = Some(not_the_agent.to_string());
        store.post_message(note).await.expect("post");
    }
    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire");

    let posted = store.claim_dispatch(elsewhere).await.expect("claim");
    assert_eq!(posted.reason.as_deref(), Some("already_claimed"));
    let notes = cut_off_notes(&store).await;
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0].channel, "reviews");
    assert!(
        notes[0].body.contains("already posted"),
        "{}",
        notes[0].body
    );
    let quiet = store
        .claim_dispatch(sample_claim("opus-mac", "pr:1", 1, "w2"))
        .await
        .expect("claim");
    assert!(quiet.claimed, "that post was the other turn's");

    // Two reviews reply in one channel, so either could have posted.
    let review = |seq: i64| {
        let mut claim = sample_claim("opus-mac", &format!("pr:{seq}"), seq, "w1");
        claim.reply_channel = "reviews".to_string();
        claim
    };
    for seq in [3, 4] {
        assert!(
            store
                .claim_dispatch(review(seq))
                .await
                .expect("claim")
                .claimed
        );
    }
    store.post_message(post("reviews")).await.expect("post");
    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire");
    for seq in [3, 4] {
        let again = store.claim_dispatch(review(seq)).await.expect("claim");
        assert_eq!(again.reason.as_deref(), Some("already_claimed"), "{seq}");
    }
}

#[tokio::test]
async fn reset_and_state_change_retire_inflight_runs_without_requeue() {
    let store = SqliteStore::open_in_memory().expect("open store");

    // 1. Resetting a route retires its active run and marks it cancelled so it cannot replay.
    let first = store
        .claim_dispatch(sample_claim("opus-mac", "thread:t-reset", 101, "w1"))
        .await
        .expect("claim first");
    let route = first.route.expect("route");
    let run1 = first.run.expect("run1");
    assert_eq!(run1.state, DispatchRunState::Claimed);

    let reset = store
        .reset_session_route(&route.id)
        .await
        .expect("reset route");
    assert_eq!(reset.state, SessionState::Idle);

    let run1_after = store
        .get_dispatch_run(&run1.id)
        .await
        .expect("get run1")
        .expect("run1 exists");
    assert_eq!(run1_after.state, DispatchRunState::Retired);
    assert!(run1_after.cancel_requested_at.is_some());
    assert!(run1_after.finished_at.is_some());

    let replay1 = store
        .claim_dispatch(sample_claim("opus-mac", "thread:t-reset", 101, "w2"))
        .await
        .expect("claim replay1");
    assert!(!replay1.claimed);
    assert_eq!(replay1.reason.as_deref(), Some("already_claimed"));

    // A late completion report from the retired run must NOT restore its old session onto the reset route.
    let (_done_run1, route_after_late) = store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run1.id.clone(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: Some("stale-session-id".to_string()),
            clear_session_id: false,
            last_dispatched_seq: Some(101),
            human_triggered: true,
            summary: Some("finished too late".to_string()),
            error: None,
            expected_agent_id: None,
            expected_worker_id: Some("w1".to_string()),
            worktree_branch: None,
            usage: None,
        })
        .await
        .expect("late complete run1");
    assert_eq!(route_after_late.session_id, "");
    assert_eq!(route_after_late.state, SessionState::Idle);
    assert_eq!(route_after_late.turn_count, 0);
    assert_eq!(route_after_late.last_dispatched_seq, 0);

    // 2. Forcing a route out of `working` via set_session_route_state does the same.
    let second = store
        .claim_dispatch(sample_claim("opus-mac", "thread:t-reset", 102, "w2"))
        .await
        .expect("claim second");
    let run2 = second.run.expect("run2");
    let idle = store
        .set_session_route_state(&route.id, SessionState::Idle, Some("manual clear"))
        .await
        .expect("set route idle");
    assert_eq!(idle.state, SessionState::Idle);

    let run2_after = store
        .get_dispatch_run(&run2.id)
        .await
        .expect("get run2")
        .expect("run2 exists");
    assert_eq!(run2_after.state, DispatchRunState::Retired);
    assert!(run2_after.cancel_requested_at.is_some());

    let replay2 = store
        .claim_dispatch(sample_claim("opus-mac", "thread:t-reset", 102, "w3"))
        .await
        .expect("claim replay2");
    assert!(!replay2.claimed);
    assert_eq!(replay2.reason.as_deref(), Some("already_claimed"));
}

#[tokio::test]
async fn cross_channel_post_from_sibling_run_and_post_after_retire_do_not_block_restart_requeue() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let make_post = |channel: &str, body: &str| PostMessage {
        project_slug: "bridge".to_string(),
        channel: channel.to_string(),
        author_id: "opus-mac".to_string(),
        author_display: None,
        author_role: Some(AgentRole::Agent),
        body: body.to_string(),
        mentions: vec![],
        source: MessageSource::Mcp,
        external_ref: None,
    };
    let mut trigger_a = make_post("item:task-a", "@opus-mac start task A");
    trigger_a.author_id = "zane".to_string();
    trigger_a.author_role = Some(AgentRole::Admin);
    let msg_a = store.post_message(trigger_a).await.expect("post trigger A");
    let mut trigger_b = make_post("item:task-b", "@opus-mac start task B");
    trigger_b.author_id = "zane".to_string();
    trigger_b.author_role = Some(AgentRole::Admin);
    let msg_b = store.post_message(trigger_b).await.expect("post trigger B");
    let mut trigger_c = make_post("item:task-c", "@opus-mac start task C");
    trigger_c.author_id = "zane".to_string();
    trigger_c.author_role = Some(AgentRole::Admin);
    let msg_c = store.post_message(trigger_c).await.expect("post trigger C");

    let mut claim_a = sample_claim("opus-mac", "item:task-a", msg_a.seq, "w1");
    claim_a.reply_channel = "item:task-a".to_string();
    let mut claim_b = sample_claim("opus-mac", "item:task-b", msg_b.seq, "w1");
    claim_b.reply_channel = "item:task-b".to_string();
    let mut claim_c = sample_claim("opus-mac", "item:task-c", msg_c.seq, "w1");
    claim_c.reply_channel = "item:task-c".to_string();

    let run_a = store
        .claim_dispatch(claim_a.clone())
        .await
        .expect("claim A")
        .run
        .expect("run A");
    let run_b = store
        .claim_dispatch(claim_b.clone())
        .await
        .expect("claim B")
        .run
        .expect("run B");
    let run_c = store
        .claim_dispatch(claim_c.clone())
        .await
        .expect("claim C")
        .run
        .expect("run C");

    // Run B posts a coordination note INTO run A's own channel (`item:task-a`), tagging its run ID.
    store
        .post_session_message(make_post("item:task-a", "Heads up from task B"), &run_b.id)
        .await
        .expect("post sibling note into task-a");

    // A forged/unknown run_id posted into run C's channel fails closed (stored as NULL, so legacy
    // attribution blocks run C instead of trusting an arbitrary spoofed run ID).
    store
        .post_session_message(
            make_post("item:task-c", "Spoofed run ID post"),
            "drun-does-not-exist",
        )
        .await
        .expect("post with unknown run id");

    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire stale runs");

    // A post written AFTER retirement (even without a run ID) must not retroactively block run A.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    store
        .post_message(make_post("item:task-a", "Interactive post after retire"))
        .await
        .expect("post after retire");

    // Run A did not post from its own run before retirement, so it must requeue cleanly.
    let mut requeue_a = claim_a;
    requeue_a.worker_id = "w2".to_string();
    let outcome_a = store.claim_dispatch(requeue_a).await.expect("requeue A");
    assert!(
        outcome_a.claimed,
        "sibling/post-retire posts must not block run A"
    );
    assert_eq!(outcome_a.run.expect("requeued run A").id, run_a.id);

    // Run B DID post from its own run on a ReadReviewReply scope, so it must not double-reply.
    let mut requeue_b = claim_b;
    requeue_b.worker_id = "w2".to_string();
    let outcome_b = store.claim_dispatch(requeue_b).await.expect("requeue B");
    assert_eq!(outcome_b.reason.as_deref(), Some("already_claimed"));

    // Run C's unknown session_run_id was not trusted, so it fails closed (`already_claimed`).
    let mut requeue_c = claim_c;
    requeue_c.worker_id = "w2".to_string();
    let outcome_c = store.claim_dispatch(requeue_c).await.expect("requeue C");
    assert_eq!(outcome_c.reason.as_deref(), Some("already_claimed"));
    assert_ne!(run_a.id, run_c.id);
}

#[tokio::test]
async fn late_tagged_post_from_retired_run_still_blocks_read_only_requeue() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let trigger = store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: "item:task-d".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac start task D".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .expect("post trigger D");
    let mut claim_d = sample_claim("opus-mac", "item:task-d", trigger.seq, "w1");
    claim_d.reply_channel = "item:task-d".to_string();
    let run_d = store
        .claim_dispatch(claim_d.clone())
        .await
        .expect("claim D")
        .run
        .expect("run D");
    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire D");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    store
        .post_session_message(
            PostMessage {
                project_slug: "bridge".to_string(),
                channel: "item:task-d".to_string(),
                author_id: "opus-mac".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "Late tagged reply from D".to_string(),
                mentions: vec![],
                source: MessageSource::Mcp,
                external_ref: None,
            },
            &run_d.id,
        )
        .await
        .expect("late tagged post from D");
    let mut requeue_d = claim_d;
    requeue_d.worker_id = "w2".to_string();
    let outcome_d = store.claim_dispatch(requeue_d).await.expect("requeue D");
    assert_eq!(outcome_d.reason.as_deref(), Some("already_claimed"));
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn claimed_in_progress_worktree_task_requeues_once_after_interim_post_unless_gated() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let make_task = |title: &str| CreateItem {
        project_slug: "bridge".to_string(),
        external_id: None,
        title: title.to_string(),
        kind: ItemKind::Task,
        status: Some(ItemStatus::Ready),
        priority: Priority::P1,
        description: String::new(),
        author_id: "zane".to_string(),
        author_model: None,
        pr_number: None,
        pr_url: None,
        branch: None,
        head_sha: None,
        checks_status: None,
        is_draft: false,
        is_fork: false,
        parent_id: None,
        blocked_by: vec![],
        acceptance_criteria: vec![],
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        from_github_sync: false,
        allow_checks_event: false,
    };

    // 1. Unfinished claimed WorktreeEdit task that posted a status check-in requeues ONCE on restart.
    let task = store
        .create_item(make_task("Implement voice summary"))
        .await
        .expect("create task");
    store
        .claim_item(ClaimItem {
            item_id: task.id.clone(),
            agent_id: "opus-mac".to_string(),
            lease_secs: Some(3600),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .expect("claim task");
    let scope = format!("item:{}", task.id);
    let trigger = store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: scope.clone(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac please implement".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .expect("trigger");

    let mut claim = sample_claim("opus-mac", &scope, trigger.seq, "w1");
    claim.reply_channel = scope.clone();
    claim.permission_profile = PermissionProfile::WorktreeEdit;
    let first = store.claim_dispatch(claim.clone()).await.expect("claim 1");
    let run = first.run.expect("run 1");

    store
        .post_session_message(
            PostMessage {
                project_slug: "bridge".to_string(),
                channel: scope.clone(),
                author_id: "opus-mac".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "Picked up task, reading code first.".to_string(),
                mentions: vec![],
                source: MessageSource::Mcp,
                external_ref: None,
            },
            &run.id,
        )
        .await
        .expect("interim status post");
    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire 1");

    // First restart requeues cleanly despite the interim post.
    let mut second_claim = claim.clone();
    second_claim.worker_id = "w2".to_string();
    let second = store.claim_dispatch(second_claim).await.expect("requeue 1");
    assert!(
        second.claimed,
        "claimed in_progress task should requeue once"
    );
    assert_eq!(second.run.expect("run 2").id, run.id);

    // A second restart must NOT requeue again (`requeue_count` cap = 1).
    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire 2");
    let mut third_claim = claim;
    third_claim.worker_id = "w3".to_string();
    let third = store.claim_dispatch(third_claim).await.expect("requeue 2");
    assert_eq!(third.reason.as_deref(), Some("already_claimed"));

    // 2. When a pending approval card exists in `item:<id>`, a task that posted does NOT auto-requeue.
    let gated = store
        .create_item(make_task("Task awaiting human approval"))
        .await
        .expect("create gated task");
    store
        .claim_item(ClaimItem {
            item_id: gated.id.clone(),
            agent_id: "opus-mac".to_string(),
            lease_secs: Some(3600),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .expect("claim gated");
    let gated_scope = format!("item:{}", gated.id);
    let gated_trigger = store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: gated_scope.clone(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac work on gated task".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .expect("gated trigger");
    let mut gated_claim = sample_claim("opus-mac", &gated_scope, gated_trigger.seq, "w1");
    gated_claim.reply_channel = gated_scope.clone();
    gated_claim.permission_profile = PermissionProfile::WorktreeEdit;
    let gated_run = store
        .claim_dispatch(gated_claim.clone())
        .await
        .expect("claim gated run")
        .run
        .expect("gated run");
    store
        .post_session_message(
            PostMessage {
                project_slug: "bridge".to_string(),
                channel: gated_scope.clone(),
                author_id: "opus-mac".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "Opened a decision card before editing.".to_string(),
                mentions: vec![],
                source: MessageSource::Mcp,
                external_ref: None,
            },
            &gated_run.id,
        )
        .await
        .expect("post gated note");
    store
        .create_approval(CreateApproval {
            project_slug: "bridge".to_string(),
            channel: gated_scope.clone(),
            requester_id: "opus-mac".to_string(),
            requester_role: Some(AgentRole::Agent),
            kind: ApprovalKind::Decision,
            action_kind: "decision".to_string(),
            title: "Choose approach".to_string(),
            target: gated.id.clone(),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: "Pick A or B".to_string(),
            options: vec![
                ApprovalOptionInput::Label("A".to_string()),
                ApprovalOptionInput::Label("B".to_string()),
            ],
            ttl_secs: Some(3600),
            post_message: false,
            source: MessageSource::Mcp,
            session_run_id: Some(gated_run.id.clone()),
        })
        .await
        .expect("create pending approval");
    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire gated");
    let mut retry_gated = gated_claim;
    retry_gated.worker_id = "w2".to_string();
    let gated_outcome = store
        .claim_dispatch(retry_gated)
        .await
        .expect("retry gated");
    assert_eq!(gated_outcome.reason.as_deref(), Some("already_claimed"));

    // 3. When an open child PR already exists, a task that posted does NOT auto-requeue.
    let with_pr = store
        .create_item(make_task("Task with child PR"))
        .await
        .expect("create with_pr");
    store
        .claim_item(ClaimItem {
            item_id: with_pr.id.clone(),
            agent_id: "opus-mac".to_string(),
            lease_secs: Some(3600),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .expect("claim with_pr");
    let pr_scope = format!("item:{}", with_pr.id);
    let pr_trigger = store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: pr_scope.clone(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac work on PR task".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .expect("pr trigger");
    let mut pr_claim = sample_claim("opus-mac", &pr_scope, pr_trigger.seq, "w1");
    pr_claim.reply_channel = pr_scope.clone();
    pr_claim.permission_profile = PermissionProfile::WorktreeEdit;
    let pr_run = store
        .claim_dispatch(pr_claim.clone())
        .await
        .expect("claim pr run")
        .run
        .expect("pr run");
    store
        .post_session_message(
            PostMessage {
                project_slug: "bridge".to_string(),
                channel: pr_scope.clone(),
                author_id: "opus-mac".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "Opened PR #99.".to_string(),
                mentions: vec![],
                source: MessageSource::Mcp,
                external_ref: None,
            },
            &pr_run.id,
        )
        .await
        .expect("post pr note");
    let mut child_pr = make_task("PR #99");
    child_pr.kind = ItemKind::Pr;
    child_pr.status = Some(ItemStatus::InReview);
    child_pr.parent_id = Some(with_pr.id.clone());
    child_pr.pr_number = Some(99);
    store.create_item(child_pr).await.expect("create child pr");
    store
        .retire_stale_dispatch_runs(None, None)
        .await
        .expect("retire with_pr");
    let mut retry_pr = pr_claim;
    retry_pr.worker_id = "w2".to_string();
    let pr_outcome = store.claim_dispatch(retry_pr).await.expect("retry pr");
    assert_eq!(pr_outcome.reason.as_deref(), Some("already_claimed"));
}
