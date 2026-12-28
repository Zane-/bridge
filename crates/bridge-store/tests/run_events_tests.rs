//! Store tests for run event retention: the per-run cap and the single truncation marker.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    AgentRole, BridgeStore, ClaimDispatch, EVENTS_TRUNCATED_REASON, MAX_RUN_EVENT_BATCH,
    MAX_RUN_EVENTS, MessageSource, PermissionProfile, RunEventData, RunEventInput,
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
            .append_run_events(&run.id, batch(), Some("opus-mac"))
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

    // Oversized batches are refused outright.
    let mut too_big = batch();
    too_big.push(too_big[0].clone());
    assert!(
        store
            .append_run_events(&run.id, too_big, None)
            .await
            .is_err()
    );
}
