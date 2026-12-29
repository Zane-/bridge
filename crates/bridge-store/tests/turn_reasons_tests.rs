//! Store tests for splitting an agent's turns and their cost by what started them.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, AgentRole, AgentRunStats, BridgeStore, ClaimDispatch,
    CompleteDispatchRun, CreateInvite, DispatchRunState, MemberRole, Message, MessageSource,
    PermissionProfile, PostMessage, RedeemInvite, RunUsage, SYSTEM_AUTHOR_ID, SessionState,
    TurnReason, UpsertProject, UsdCost,
};
use bridge_store::SqliteStore;

async fn post(
    store: &SqliteStore,
    author: &str,
    role: AgentRole,
    source: MessageSource,
    external_ref: Option<String>,
) -> Message {
    store
        .post_message(PostMessage {
            project_slug: "bridge".into(),
            channel: "general".into(),
            author_id: author.into(),
            author_display: None,
            author_role: Some(role),
            body: "@opus-mac please look".into(),
            mentions: vec!["opus-mac".into()],
            source,
            external_ref,
        })
        .await
        .unwrap()
}

/// Runs one turn for `trigger` that reports `cost` for itself, or none.
async fn turn(store: &SqliteStore, trigger: &Message, cost: Option<f64>) {
    let run = store
        .claim_dispatch(ClaimDispatch {
            agent_id: "opus-mac".into(),
            project_slug: trigger.project_slug.clone(),
            scope_key: "channel:general".into(),
            reply_channel: "general".into(),
            runtime: "claude".into(),
            cwd: "/tmp".into(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            preassigned_session_id: None,
            trigger_seq: trigger.seq,
            trigger_source: trigger.source,
            trigger_author_id: trigger.author_id.clone(),
            trigger_author_role: trigger.author_role,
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
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(trigger.seq),
            human_triggered: true,
            summary: None,
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: cost.map(|usd| RunUsage {
                cost_usd: Some(UsdCost::from_usd(usd)),
                cost_is_per_turn: true,
                ..RunUsage::default()
            }),
        })
        .await
        .unwrap();
}

async fn stats(store: &SqliteStore) -> AgentRunStats {
    store
        .agent_run_stats("opus-mac", "2020-01-01T00:00:00Z", 7)
        .await
        .unwrap()
}

fn split(stats: &AgentRunStats) -> Vec<(TurnReason, i64, f64, i64)> {
    stats
        .by_reason
        .iter()
        .map(|r| (r.reason, r.runs, r.cost_usd.as_usd(), r.cost_reported_runs))
        .collect()
}

#[tokio::test]
async fn turns_and_cost_are_split_by_what_started_them() {
    let store = SqliteStore::open_in_memory().unwrap();
    let changes = format!("{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}rule-1:creq:review-1");
    let (web, mcp) = (MessageSource::Web, MessageSource::Mcp);
    for (author, role, source, external_ref, cost) in [
        ("neon-mac", AgentRole::Agent, mcp, None, Some(0.5)),
        ("neon-mac", AgentRole::Agent, mcp, None, None),
        ("neon-mac", AgentRole::Agent, mcp, None, Some(0.25)),
        ("zane", AgentRole::Admin, web, None, Some(1.0)),
        ("zane", AgentRole::Admin, web, None, None),
        (
            SYSTEM_AUTHOR_ID,
            AgentRole::Agent,
            MessageSource::System,
            Some(changes),
            None,
        ),
    ] {
        let trigger = post(&store, author, role, source, external_ref).await;
        turn(&store, &trigger, cost).await;
    }

    let stats = stats(&store).await;
    assert_eq!(
        split(&stats),
        [
            (TurnReason::Agent, 3, 0.75, 2),
            (TurnReason::Person, 2, 1.0, 1),
            (TurnReason::ChangesRequested, 1, 0.0, 0),
        ]
    );
    // The split accounts for every run and every reported cost.
    let runs: i64 = stats.by_reason.iter().map(|r| r.runs).sum();
    let cost: i64 = stats.by_reason.iter().map(|r| r.cost_usd.0).sum();
    assert_eq!((runs, cost), (stats.runs, stats.cost_usd.0));
}

#[tokio::test]
async fn a_members_own_message_counts_as_a_person() {
    let store = SqliteStore::open_in_memory().unwrap();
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
        .unwrap();
    let invite = CreateInvite {
        project_slug: "bridge".into(),
        role: MemberRole::Contributor,
        created_by: "zane".into(),
        expires_in_secs: None,
    };
    let code = store.create_invite(invite).await.unwrap().code;
    let redeem = RedeemInvite {
        code,
        handle: "sam".into(),
        display_name: None,
    };
    let member = store.redeem_invite(redeem).await.unwrap().member;

    // Members sign in with the `agent` role, as their agents do.
    for author in ["Sam", "sam-bot"] {
        let trigger = post(&store, author, AgentRole::Agent, MessageSource::Web, None).await;
        turn(&store, &trigger, None).await;
    }
    let expected = [
        (TurnReason::Person, 1, 0.0, 0),
        (TurnReason::Agent, 1, 0.0, 0),
    ];
    assert_eq!(split(&stats(&store).await), expected);

    // Removing the member doesn't rewrite what happened.
    store.revoke_member(&member.id).await.unwrap();
    assert_eq!(split(&stats(&store).await), expected);
}

#[tokio::test]
async fn a_turn_outlives_the_message_that_started_it() {
    let dir = std::env::temp_dir().join(format!("bridge-reasons-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bridge.db");
    let store = SqliteStore::open(&path).unwrap();
    let hub_ref = format!("{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}rule-1:vfail:run-1");
    for (author, role, source, external_ref) in [
        ("zane", AgentRole::Admin, MessageSource::Web, None),
        (
            SYSTEM_AUTHOR_ID,
            AgentRole::Agent,
            MessageSource::System,
            Some(hub_ref),
        ),
    ] {
        let trigger = post(&store, author, role, source, external_ref).await;
        turn(&store, &trigger, None).await;
    }
    let reasons = |stats: AgentRunStats| -> Vec<TurnReason> {
        stats.by_reason.iter().map(|r| r.reason).collect()
    };
    assert_eq!(
        reasons(stats(&store).await),
        [TurnReason::Person, TurnReason::VerificationFailed]
    );

    // Deleting a thread or task deletes its messages.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM messages", [])
        .unwrap();
    assert_eq!(
        reasons(stats(&store).await),
        [TurnReason::Person, TurnReason::OtherHub]
    );
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}
