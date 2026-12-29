//! Whom each message and dispatched run is recorded as starting from.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    AgentRole, BridgeStore, ClaimDispatch, CompleteDispatchRun, CreateToken, DispatchRun,
    DispatchRunState, MessageSource, Origin, PermissionProfile, PostMessage, SessionState,
};
use bridge_store::SqliteStore;

/// A hub with one member, `sam`, who posts as `sam` and runs the agent `sam-bot`.
async fn hub() -> (SqliteStore, String) {
    let store = SqliteStore::open_in_memory().unwrap();
    let sam = store.create_member("Sam").await.unwrap();
    for handle in ["sam", "sam-bot"] {
        let token = CreateToken {
            name: handle.to_string(),
            agent_id: handle.to_string(),
            role: AgentRole::Agent,
            model: None,
        };
        store.create_member_token(&sam.id, token).await.unwrap();
    }
    (store, sam.id)
}

/// Both the hub owner and a member.
fn owner_and(member_id: &str) -> Origin {
    Origin::least(Some(Origin::owner()), Some(Origin::member(member_id))).unwrap()
}

fn message(author: &str, source: MessageSource) -> PostMessage {
    PostMessage {
        project_slug: "bridge".to_string(),
        channel: "general".to_string(),
        author_id: author.to_string(),
        author_display: None,
        author_role: Some(AgentRole::Agent),
        body: "hello".to_string(),
        mentions: Vec::new(),
        source,
        external_ref: None,
    }
}

async fn post(store: &SqliteStore, author: &str, source: MessageSource) -> i64 {
    store
        .post_message(message(author, source))
        .await
        .unwrap()
        .seq
}

async fn origin(store: &SqliteStore, seq: i64) -> Option<Origin> {
    store.message_origin(seq).await.unwrap()
}

async fn claim(
    store: &SqliteStore,
    agent: &str,
    scope: &str,
    trigger_seq: i64,
    coalesced_seqs: &[i64],
) -> DispatchRun {
    store
        .claim_dispatch(ClaimDispatch {
            agent_id: agent.to_string(),
            project_slug: "bridge".to_string(),
            scope_key: scope.to_string(),
            reply_channel: "general".to_string(),
            runtime: "mock".to_string(),
            cwd: "/tmp".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            preassigned_session_id: None,
            trigger_seq,
            trigger_source: MessageSource::Web,
            trigger_author_id: "someone".to_string(),
            trigger_author_role: Some(AgentRole::Agent),
            coalesced_seqs: coalesced_seqs.to_vec(),
            worker_id: "w".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await
        .unwrap()
        .run
        .expect("claimed")
}

async fn finish(store: &SqliteStore, run: &DispatchRun) {
    store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run.id.clone(),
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
        .unwrap();
}

#[tokio::test]
async fn direct_posts_belong_to_whoever_holds_the_handle() {
    let (store, sam) = hub().await;

    let owner = post(&store, "zane", MessageSource::Web).await;
    let member = post(&store, "SAM", MessageSource::Mcp).await;
    assert_eq!(origin(&store, owner).await, Some(Origin::owner()));
    assert_eq!(origin(&store, member).await, Some(Origin::member(sam)));

    // No person the hub can verify is behind these.
    for source in [
        MessageSource::System,
        MessageSource::Discord,
        MessageSource::GitHub,
        MessageSource::Dispatched,
    ] {
        let seq = post(&store, "opus-mac", source).await;
        assert_eq!(origin(&store, seq).await, None, "{source}");
    }
}

#[tokio::test]
async fn a_members_request_stays_theirs_across_agent_relays() {
    let (store, sam) = hub().await;
    let sams = Some(Origin::member(sam));

    let ask = post(&store, "sam", MessageSource::Web).await;
    let first = claim(&store, "opus-mac", "a", ask, &[]).await;
    assert_eq!(first.origin, sams);
    let handoff = post(&store, "opus-mac", MessageSource::Dispatched).await;
    assert_eq!(origin(&store, handoff).await, sams);
    finish(&store, &first).await;

    let second = claim(&store, "neon-mac", "a", handoff, &[]).await;
    assert_eq!(second.origin, sams);
    let back = post(&store, "neon-mac", MessageSource::Dispatched).await;
    assert_eq!(origin(&store, back).await, sams);
}

#[tokio::test]
async fn a_batch_takes_its_least_access() {
    let (store, sam) = hub().await;
    let owner = post(&store, "zane", MessageSource::Web).await;
    let member = post(&store, "sam", MessageSource::Web).await;
    let system = post(&store, "bridge", MessageSource::System).await;
    let latest = post(&store, "zane", MessageSource::Web).await;

    let alone = claim(&store, "opus-mac", "a", latest, &[owner]).await;
    assert_eq!(alone.origin, Some(Origin::owner()));
    let with_member = claim(&store, "opus-mac", "b", owner, &[member]).await;
    assert_eq!(with_member.origin, Some(owner_and(&sam)));
    let with_unrecorded = claim(&store, "neon-mac", "c", latest, &[member, system]).await;
    let expected = Origin {
        unrecorded: true,
        ..owner_and(&sam)
    };
    assert_eq!(with_unrecorded.origin, Some(expected));
    // With no member to name, there is nothing to keep.
    let nobody = claim(&store, "neon-mac", "e", system, &[]).await;
    assert_eq!(nobody.origin, None);
    let missing = claim(&store, "neon-mac", "d", 9_999, &[]).await;
    assert_eq!(missing.origin, None);
}

#[tokio::test]
async fn a_members_agent_never_speaks_for_more_than_the_member() {
    let (store, sam) = hub().await;
    let ask = post(&store, "zane", MessageSource::Web).await;

    let run = claim(&store, "sam-bot", "a", ask, &[]).await;
    assert_eq!(run.origin, Some(owner_and(&sam)));
    let reply = store
        .post_session_message(message("sam-bot", MessageSource::Dispatched), &run.id)
        .await
        .unwrap();
    assert_eq!(origin(&store, reply.seq).await, Some(owner_and(&sam)));
}

#[tokio::test]
async fn a_named_run_is_exact_and_an_unnamed_one_takes_the_least_active() {
    let (store, sam) = hub().await;
    let owner = post(&store, "zane", MessageSource::Web).await;
    let member = post(&store, "sam", MessageSource::Web).await;
    let owners_run = claim(&store, "opus-mac", "a", owner, &[]).await;
    let members_run = claim(&store, "opus-mac", "b", member, &[]).await;

    let named = store
        .post_session_message(
            message("opus-mac", MessageSource::Dispatched),
            &owners_run.id,
        )
        .await
        .unwrap();
    assert_eq!(origin(&store, named.seq).await, Some(Origin::owner()));

    let unnamed = post(&store, "opus-mac", MessageSource::Dispatched).await;
    assert_eq!(origin(&store, unnamed).await, Some(owner_and(&sam)));

    // Another agent's run says nothing about this session.
    let borrowed = store
        .post_session_message(
            message("neon-mac", MessageSource::Dispatched),
            &owners_run.id,
        )
        .await
        .unwrap();
    assert_eq!(origin(&store, borrowed.seq).await, None);

    finish(&store, &owners_run).await;
    finish(&store, &members_run).await;
    let after = post(&store, "opus-mac", MessageSource::Dispatched).await;
    assert_eq!(origin(&store, after).await, None);
}
