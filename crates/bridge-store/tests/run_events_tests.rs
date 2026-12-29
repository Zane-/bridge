//! Store tests for run event retention (the per-run cap and its truncation marker) and for
//! splitting session cost totals into per-turn costs.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    AgentRole, BridgeStore, ClaimDispatch, CompleteDispatchRun, DispatchRun, DispatchRunState,
    EVENTS_TRUNCATED_REASON, MAX_RUN_EVENT_BATCH, MAX_RUN_EVENTS, MessageSource, PermissionProfile,
    RunEventData, RunEventInput, RunUsage, SessionCost, SessionState, UsdCost,
};
use bridge_store::SqliteStore;

#[tokio::test]
async fn run_events_stop_at_the_cap_with_one_truncation_marker() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let run = store
        .claim_dispatch(ClaimDispatch {
            agent_id: "opus-mac".into(),
            project_slug: "bridge".into(),
            scope_key: "thread:t".into(),
            reply_channel: "thread:t".into(),
            runtime: "claude".into(),
            cwd: "/tmp".into(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            preassigned_session_id: Some("s".into()),
            trigger_seq: 1,
            trigger_source: MessageSource::Web,
            trigger_author_id: "zane".into(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            worker_id: "w".into(),
            force_rotate: false,
            streams_events: true,
        })
        .await
        .unwrap()
        .run
        .unwrap();

    let batch = || -> Vec<RunEventInput> {
        (0..MAX_RUN_EVENT_BATCH)
            .map(|i| RunEventInput {
                ts: None,
                data: RunEventData::Text {
                    text: format!("line {i}"),
                },
            })
            .collect()
    };
    let batches = usize::try_from(MAX_RUN_EVENTS).unwrap() / MAX_RUN_EVENT_BATCH + 2;
    for _ in 0..batches {
        store
            .append_run_events(&run.id, batch(), Some("opus-mac"), None)
            .await
            .unwrap();
    }
    let run = store.get_dispatch_run(&run.id).await.unwrap().unwrap();
    assert_eq!(run.event_count, MAX_RUN_EVENTS);

    let (tail, has_more) = store
        .list_run_events(&run.id, MAX_RUN_EVENTS - 2, 10)
        .await
        .unwrap();
    assert!(!has_more);
    assert_eq!(tail.len(), 2);
    assert!(matches!(
        &tail[1].data,
        RunEventData::State { reason: Some(r), .. } if r == EVENTS_TRUNCATED_REASON
    ));

    // Usage still reaches the run once its log is full.
    let usage = RunEventInput {
        ts: None,
        data: RunEventData::Usage(RunUsage {
            input_tokens: Some(12),
            cost_usd: Some(UsdCost::from_usd(5.0)),
            cost_is_per_turn: true,
            ..RunUsage::default()
        }),
    };
    let (run, stored) = store
        .append_run_events(&run.id, vec![usage], None, None)
        .await
        .unwrap();
    assert_eq!(stored, []);
    assert_eq!(run.input_tokens, Some(12));
    assert_eq!(run.cost_usd, Some(UsdCost::from_usd(5.0)));

    // Oversized batches are refused outright.
    let mut too_big = batch();
    too_big.push(too_big[0].clone());
    assert!(
        store
            .append_run_events(&run.id, too_big, None, None)
            .await
            .is_err()
    );
}

/// Claims the next turn on one route and completes it with `usage`.
async fn finish_turn(
    store: &SqliteStore,
    seq: i64,
    run_state: DispatchRunState,
    usage: Option<RunUsage>,
) -> DispatchRun {
    let run = store
        .claim_dispatch(ClaimDispatch {
            agent_id: "opus-mac".into(),
            project_slug: "bridge".into(),
            scope_key: "thread:cost".into(),
            reply_channel: "thread:cost".into(),
            runtime: "claude".into(),
            cwd: "/tmp".into(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            preassigned_session_id: None,
            trigger_seq: seq,
            trigger_source: MessageSource::Web,
            trigger_author_id: "zane".into(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            worker_id: "w".into(),
            force_rotate: false,
            streams_events: true,
        })
        .await
        .unwrap()
        .run
        .expect("claimed");
    store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run.id,
            run_state,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(seq),
            human_triggered: true,
            summary: None,
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage,
        })
        .await
        .unwrap()
        .0
}

fn session_total(session_id: &str, usd: f64) -> RunUsage {
    RunUsage {
        session_cost: Some(SessionCost {
            session_id: session_id.into(),
            total_usd: UsdCost::from_usd(usd),
        }),
        ..RunUsage::default()
    }
}

fn cents(run: &DispatchRun) -> Option<i64> {
    run.cost_usd.map(|c| c.0 / 10_000)
}

#[tokio::test]
async fn session_totals_become_per_turn_costs() {
    use DispatchRunState::{Succeeded, TimedOut};
    let store = SqliteStore::open_in_memory().expect("open store");

    // A first run whose retry resumed its own session is charged for the whole session.
    let first = finish_turn(&store, 1, Succeeded, Some(session_total("a", 0.10))).await;
    assert_eq!(cents(&first), Some(10));
    let second = finish_turn(&store, 2, Succeeded, Some(session_total("a", 0.35))).await;
    assert_eq!(cents(&second), Some(25));

    // The recorded event carries the turn's figure, not the session's.
    let (events, _) = store.list_run_events(&second.id, 0, 10).await.unwrap();
    assert!(events.iter().any(|e| matches!(
        &e.data,
        RunEventData::Usage(u) if u.cost_usd == second.cost_usd && u.session_cost.is_none()
    )));

    // A timed-out turn reports nothing, so the next difference may include its spend.
    let timed_out = finish_turn(&store, 3, TimedOut, None).await;
    assert_eq!(cents(&timed_out), None);
    let after_gap = finish_turn(&store, 4, Succeeded, Some(session_total("a", 0.90))).await;
    assert_eq!(cents(&after_gap), None);
    let recovered = finish_turn(&store, 5, Succeeded, Some(session_total("a", 1.00))).await;
    assert_eq!(cents(&recovered), Some(10));

    // A total that went backwards or did not move says nothing about this turn.
    let backwards = finish_turn(&store, 6, Succeeded, Some(session_total("a", 0.50))).await;
    assert_eq!(cents(&backwards), None);
    let unmoved = finish_turn(&store, 7, Succeeded, Some(session_total("a", 0.50))).await;
    assert_eq!(cents(&unmoved), None);

    // A new session does not subtract the old one's total.
    let rotated = finish_turn(&store, 8, Succeeded, Some(session_total("b", 0.07))).await;
    assert_eq!(cents(&rotated), Some(7));

    let stats = store
        .agent_run_stats("opus-mac", "2020-01-01T00:00:00Z", 7)
        .await
        .unwrap();
    assert_eq!(stats.runs, 8);
    assert_eq!(stats.cost_reported_runs, 4);
    assert_eq!(stats.cost_usd, UsdCost::from_usd(0.52));
}

#[tokio::test]
async fn costs_stored_before_turns_were_split_are_not_reported() {
    let dir = std::env::temp_dir().join(format!("bridge-cost-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bridge.db");
    let store = SqliteStore::open(&path).expect("open store");
    let old = finish_turn(&store, 1, DispatchRunState::Succeeded, None).await;
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE dispatch_runs SET cost_micros = 5000000", [])
        .unwrap();

    let old = store.get_dispatch_run(&old.id).await.unwrap().unwrap();
    assert_eq!(old.cost_usd, None);
    let next = finish_turn(
        &store,
        2,
        DispatchRunState::Succeeded,
        Some(session_total("a", 5.25)),
    )
    .await;
    assert_eq!(next.cost_usd, None);
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_claude_cost_from_an_older_dispatcher_is_not_taken_as_per_turn() {
    let store = SqliteStore::open_in_memory().expect("open store");
    for (seq, usd) in [(1, 0.10), (2, 0.20), (3, 0.30)] {
        let usage: RunUsage =
            serde_json::from_value(serde_json::json!({ "input_tokens": 9, "cost_usd": usd }))
                .unwrap();
        let run = finish_turn(&store, seq, DispatchRunState::Succeeded, Some(usage)).await;
        assert_eq!((run.cost_usd, run.input_tokens), (None, Some(9)));
    }
    let stats = store
        .agent_run_stats("opus-mac", "2020-01-01T00:00:00Z", 7)
        .await
        .unwrap();
    assert_eq!((stats.runs, stats.cost_reported_runs), (3, 0));
}

#[tokio::test]
async fn a_previous_run_that_ended_after_this_one_began_is_no_baseline() {
    let dir = std::env::temp_dir().join(format!("bridge-cost-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bridge.db");
    let store = SqliteStore::open(&path).expect("open store");
    let done = DispatchRunState::Succeeded;
    let first = finish_turn(&store, 1, done, Some(session_total("a", 1.30))).await;
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE dispatch_runs SET finished_at = '2999-01-01T00:00:00Z' WHERE id = ?1",
            [&first.id],
        )
        .unwrap();
    let overlapped = finish_turn(&store, 2, done, Some(session_total("a", 1.50))).await;
    assert_eq!(overlapped.cost_usd, None);
    let next = finish_turn(&store, 3, done, Some(session_total("a", 1.75))).await;
    assert_eq!(cents(&next), Some(25));
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}
