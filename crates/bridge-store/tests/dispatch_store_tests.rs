//! Integration tests for auto-routing dispatcher store primitives:
//! record-first atomic claims, dedup, pause control, route lifecycle, stale recovery, and waiters.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    AgentRole, BridgeError, BridgeStore, ClaimDispatch, CompleteDispatchRun, DispatchRouteFilter,
    DispatchRunState, HubEvent, MessageSource, PermissionProfile, PostMessage, SessionState,
    UpdateDispatchRunWorkspace,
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
        cwd: "/Users/zane/Projects/bridge".to_string(),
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
    let claim = |worker: &str| sample_claim("opus-mac", "pr:7", 10, worker);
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
    let third = store.claim_dispatch(claim("w3")).await.expect("claim");
    assert!(!third.claimed);
    assert_eq!(third.reason.as_deref(), Some("already_claimed"));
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
