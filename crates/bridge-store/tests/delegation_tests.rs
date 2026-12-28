//! Who may turn a message into an edit session.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    AgentRole, BridgeStore, ClaimDispatch, ClaimDispatchOutcome, CreateToken, DelegationGrant,
    MemberRole, MessageSource, PermissionProfile, PostMessage, TALK_ONLY_CLAIM_REASON,
    UpdateDispatchRunWorkspace, UpsertProject,
};
use bridge_store::SqliteStore;

async fn project(store: &SqliteStore) {
    store
        .upsert_project(UpsertProject {
            slug: "bridge".to_string(),
            name: "Bridge".to_string(),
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

/// Adds a member who posts as `handle` and owns the agent `<handle>-bot`.
async fn join(store: &SqliteStore, handle: &str, role: MemberRole) -> String {
    let member = store.create_member(handle).await.unwrap();
    for agent_id in [handle.to_string(), format!("{handle}-bot")] {
        let token = CreateToken {
            name: agent_id.clone(),
            agent_id,
            role: AgentRole::Agent,
            model: None,
        };
        store.create_member_token(&member.id, token).await.unwrap();
    }
    store
        .set_project_membership(&member.id, "bridge", role)
        .await
        .unwrap();
    member.id
}

async fn post(store: &SqliteStore, author: &str, source: MessageSource) -> i64 {
    store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: "general".to_string(),
            author_id: author.to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "please fix it".to_string(),
            mentions: Vec::new(),
            source,
            external_ref: None,
        })
        .await
        .unwrap()
        .seq
}

async fn claim(
    store: &SqliteStore,
    agent: &str,
    scope: &str,
    seqs: &[i64],
    profile: PermissionProfile,
) -> ClaimDispatchOutcome {
    let (first, rest) = seqs.split_first().expect("a trigger");
    store
        .claim_dispatch(ClaimDispatch {
            agent_id: agent.to_string(),
            project_slug: "bridge".to_string(),
            scope_key: scope.to_string(),
            reply_channel: "general".to_string(),
            runtime: "mock".to_string(),
            cwd: "/tmp".to_string(),
            worktree_branch: None,
            permission_profile: profile,
            preassigned_session_id: None,
            trigger_seq: *first,
            trigger_source: MessageSource::Web,
            trigger_author_id: "someone".to_string(),
            trigger_author_role: Some(AgentRole::Agent),
            coalesced_seqs: rest.to_vec(),
            worker_id: "w".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await
        .unwrap()
}

/// Whether `agent` gets an edit session for one new message from each author. Each call needs its
/// own scope.
async fn works(store: &SqliteStore, agent: &str, scope: &str, authors: &[&str]) -> bool {
    let mut seqs = Vec::new();
    for &author in authors {
        let source = if author == "bridge" {
            MessageSource::System
        } else {
            MessageSource::Web
        };
        seqs.push(post(store, author, source).await);
    }
    let outcome = claim(store, agent, scope, &seqs, PermissionProfile::WorktreeEdit).await;
    if !outcome.claimed {
        assert_eq!(outcome.reason.as_deref(), Some(TALK_ONLY_CLAIM_REASON));
    }
    outcome.claimed
}

#[tokio::test]
async fn a_hub_without_members_restricts_nothing() {
    let store = SqliteStore::open_in_memory().unwrap();
    assert!(works(&store, "opus-mac", "a", &["bridge"]).await);
}

#[tokio::test]
async fn a_member_needs_a_grant_before_the_owners_agents_work_for_them() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;

    assert!(!works(&store, "opus-mac", "a", &["sam"]).await);
    // Coalescing with the owner's own message does not lift it.
    assert!(!works(&store, "opus-mac", "b", &["zane", "sam"]).await);
    assert!(works(&store, "opus-mac", "c", &["zane"]).await);
    // A talk turn is always allowed.
    let ask = post(&store, "sam", MessageSource::Web).await;
    let talk = claim(
        &store,
        "opus-mac",
        "d",
        &[ask],
        PermissionProfile::ReadReviewReply,
    )
    .await;
    assert!(talk.claimed);

    store.set_delegation_grant(&sam, "bridge").await.unwrap();
    assert_eq!(
        store.list_delegation_grants("bridge").await.unwrap().len(),
        1
    );
    assert!(works(&store, "opus-mac", "e", &["zane", "sam"]).await);

    assert!(store.remove_delegation_grant(&sam, "bridge").await.unwrap());
    assert!(!works(&store, "opus-mac", "f", &["sam"]).await);
}

#[tokio::test]
async fn an_agent_relay_cannot_launder_a_members_request() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    join(&store, "sam", MemberRole::Contributor).await;
    let ask = post(&store, "sam", MessageSource::Web).await;

    let talk = claim(
        &store,
        "opus-mac",
        "a",
        &[ask],
        PermissionProfile::ReadReviewReply,
    )
    .await;
    let run = talk.run.expect("claimed");
    let handoff = store
        .post_session_message(
            PostMessage {
                project_slug: "bridge".to_string(),
                channel: "general".to_string(),
                author_id: "opus-mac".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "@neon-mac do this".to_string(),
                mentions: vec!["neon-mac".to_string()],
                source: MessageSource::Dispatched,
                external_ref: None,
            },
            &run.id,
        )
        .await
        .unwrap();
    let relayed = claim(
        &store,
        "neon-mac",
        "a",
        &[handoff.seq],
        PermissionProfile::WorktreeEdit,
    )
    .await;
    assert_eq!(relayed.reason.as_deref(), Some(TALK_ONLY_CLAIM_REASON));

    // Nor can the dispatcher widen the run it was given.
    let widened = store
        .update_dispatch_run_workspace(UpdateDispatchRunWorkspace {
            run_id: run.id,
            cwd: "/tmp".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::WorktreeEdit,
            clear_session_id: false,
            session_id: None,
            expected_agent_id: None,
        })
        .await;
    assert!(widened.is_err());
}

#[tokio::test]
async fn a_members_agent_works_for_that_member_alone() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    join(&store, "kit", MemberRole::Contributor).await;
    store.set_delegation_grant(&sam, "bridge").await.unwrap();

    assert!(works(&store, "sam-bot", "a", &["sam"]).await);
    // Being the hub owner grants nothing over someone else's agent.
    assert!(!works(&store, "sam-bot", "b", &["zane"]).await);
    assert!(!works(&store, "sam-bot", "c", &["sam", "zane"]).await);
    assert!(!works(&store, "sam-bot", "d", &["kit"]).await);
}

#[tokio::test]
async fn nobody_on_record_is_talk_once_there_are_members() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    join(&store, "sam", MemberRole::Contributor).await;
    assert!(!works(&store, "opus-mac", "a", &["bridge"]).await);
}

#[tokio::test]
async fn grants_need_a_contributing_role_and_end_with_it() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Viewer).await;
    assert!(store.set_delegation_grant(&sam, "bridge").await.is_err());

    store
        .set_project_membership(&sam, "bridge", MemberRole::Contributor)
        .await
        .unwrap();
    store.set_delegation_grant(&sam, "bridge").await.unwrap();

    // Demotion suspends it; leaving the project removes it.
    store
        .set_project_membership(&sam, "bridge", MemberRole::Viewer)
        .await
        .unwrap();
    assert!(!works(&store, "opus-mac", "a", &["sam"]).await);
    store
        .remove_project_membership(&sam, "bridge")
        .await
        .unwrap();
    store
        .set_project_membership(&sam, "bridge", MemberRole::Contributor)
        .await
        .unwrap();
    assert_eq!(
        store.list_delegation_grants("bridge").await.unwrap(),
        Vec::<DelegationGrant>::new()
    );
    assert!(!works(&store, "opus-mac", "b", &["sam"]).await);
}
