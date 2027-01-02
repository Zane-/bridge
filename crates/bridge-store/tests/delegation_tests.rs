//! Who may turn a message into an edit session.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    ActingSession, AgentRole, BridgeError, BridgeStore, ClaimDispatch, ClaimDispatchOutcome,
    CloseHandout, CompleteDispatchRun, CreateInvite, CreateItem, CreateMilestone, CreateToken,
    DelegationGrant, GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX, GOAL_PLAN_EXTERNAL_REF_PREFIX,
    GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX, HUB_OWNER_GRANTEE, HandOutTask, HandoutState,
    ItemStatus, MEMBER_LIMIT_CLAIM_REASON, MemberRole, MemberWorkGrant, MessageSource,
    MilestoneStatus, Origin, PermissionProfile, PostMessage, ReadMessagesFilter, RedeemInvite,
    ReleaseItem, ReviewVerdict, SessionRoute, SessionState, SubmitReview, TALK_ONLY_CLAIM_REASON,
    UpdateDispatchRunWorkspace, UpdateItem, UpsertProject, WORK_QUEUE_EXTERNAL_REF_PREFIX,
    milestone_auto_drive_shift_id,
};
use bridge_store::SqliteStore;
use serde_json::json;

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

/// Joins as a person does, so the member has a sign-in handle, and gives them an agent.
async fn join_by_invite(store: &SqliteStore, handle: &str) -> String {
    let invite = CreateInvite {
        project_slug: "bridge".to_string(),
        role: MemberRole::Contributor,
        created_by: "zane".to_string(),
        expires_in_secs: None,
    };
    let code = store.create_invite(invite).await.unwrap().code;
    let redeem = RedeemInvite {
        code,
        handle: handle.to_string(),
        display_name: None,
    };
    let member = store.redeem_invite(redeem).await.unwrap().member;
    let token = CreateToken {
        name: format!("{handle}-bot"),
        agent_id: format!("{handle}-bot"),
        role: AgentRole::Agent,
        model: None,
    };
    store.create_member_token(&member.id, token).await.unwrap();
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
    claim_on(store, agent, scope, seqs, profile, None).await
}

async fn claim_on(
    store: &SqliteStore,
    agent: &str,
    scope: &str,
    seqs: &[i64],
    profile: PermissionProfile,
    branch: Option<&str>,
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
            worktree_branch: branch.map(ToString::to_string),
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

/// Runs one talk turn for a new message from `author` on a route whose driver takes `session` as a
/// new session ID, and returns the session ID the turn is given.
async fn session_of_turn(store: &SqliteStore, author: &str, scope: &str, session: &str) -> String {
    let source = if author == "bridge" {
        MessageSource::System
    } else {
        MessageSource::Web
    };
    let seq = post(store, author, source).await;
    let outcome = store
        .claim_dispatch(ClaimDispatch {
            agent_id: "opus-mac".to_string(),
            project_slug: "bridge".to_string(),
            scope_key: scope.to_string(),
            reply_channel: "general".to_string(),
            runtime: "mock".to_string(),
            cwd: "/tmp".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            preassigned_session_id: Some(session.to_string()),
            trigger_seq: seq,
            trigger_source: source,
            trigger_author_id: author.to_string(),
            trigger_author_role: Some(AgentRole::Agent),
            coalesced_seqs: Vec::new(),
            worker_id: "w".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await
        .unwrap();
    finish(store, &outcome.run.unwrap().id, None).await;
    outcome.route.unwrap().session_id
}

async fn finish(store: &SqliteStore, run_id: &str, session_id: Option<&str>) -> SessionRoute {
    let input: CompleteDispatchRun = serde_json::from_value(json!({
        "run_id": run_id, "run_state": "succeeded", "session_state": "idle",
        "session_id": session_id
    }))
    .unwrap();
    store.complete_dispatch_run(input).await.unwrap().1
}

#[tokio::test]
async fn a_member_at_their_daily_limit_waits_for_the_owners_agents() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    join(&store, "kim", MemberRole::Contributor).await;
    let turn = async |agent: &str, seqs: &[i64]| {
        let outcome = claim(
            &store,
            agent,
            "item:a",
            seqs,
            PermissionProfile::ReadReviewReply,
        )
        .await;
        if let Some(run) = &outcome.run {
            finish(&store, &run.id, None).await;
        }
        outcome.reason
    };
    let held = Some(MEMBER_LIMIT_CLAIM_REASON.to_string());

    let none = store.set_member_daily_turn_limit(&sam, Some(0)).await;
    assert!(matches!(none, Err(BridgeError::InvalidInput(_))));
    let member = store
        .set_member_daily_turn_limit(&sam, Some(1))
        .await
        .unwrap();
    assert_eq!(member.daily_turn_limit, Some(1));

    // Turns on their own agent run on their own account, so they don't count.
    let ask = post(&store, "sam", MessageSource::Web).await;
    assert_eq!(turn("sam-bot", &[ask]).await, None);
    assert_eq!(turn("opus-mac", &[ask]).await, None);

    // Asking through their agent is still asking.
    let again = post(&store, "sam-bot", MessageSource::Mcp).await;
    assert_eq!(turn("opus-mac", &[again]).await, held);
    assert_eq!(turn("sam-bot", &[again]).await, None);

    // Anyone else in the batch gets it run, so a channel isn't stuck behind one person.
    let kims = post(&store, "kim", MessageSource::Web).await;
    assert_eq!(turn("opus-mac", &[kims, again]).await, None);
    let owners = post(&store, "zane", MessageSource::Web).await;
    assert_eq!(turn("opus-mac", &[owners]).await, None);
    assert_eq!(turn("opus-mac", &[again]).await, held);

    store.set_member_daily_turn_limit(&sam, None).await.unwrap();
    assert_eq!(turn("opus-mac", &[again]).await, None);
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One hub and one limit, tried every way around.
async fn a_daily_limit_holds_work_whose_origin_is_otherwise_unrecorded() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    store.set_delegation_grant(&sam, "bridge").await.unwrap();
    store
        .set_member_daily_turn_limit(&sam, Some(1))
        .await
        .unwrap();
    let turn = async |seq: i64, profile: PermissionProfile| {
        let outcome = claim(&store, "opus-mac", "item:a", &[seq], profile).await;
        if let Some(run) = &outcome.run {
            finish(&store, &run.id, None).await;
        }
        outcome.reason
    };
    let talk = PermissionProfile::ReadReviewReply;
    let held = Some(MEMBER_LIMIT_CLAIM_REASON.to_string());
    let sams_alone_on_record = Some(Origin {
        unrecorded: true,
        ..Origin::member(&sam)
    });
    let ask = post(&store, "sam", MessageSource::Web).await;
    assert_eq!(turn(ask, talk).await, None);

    // Their agent takes a turn on no message at all, and passes it on.
    let own = claim(&store, "sam-bot", "item:b", &[0], talk).await;
    let relayed = store
        .post_session_message(
            PostMessage {
                project_slug: "bridge".to_string(),
                channel: "general".to_string(),
                author_id: "sam-bot".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "@opus-mac do this".to_string(),
                mentions: vec!["opus-mac".to_string()],
                source: MessageSource::Dispatched,
                external_ref: None,
            },
            &own.run.expect("claimed").id,
        )
        .await
        .unwrap()
        .seq;
    assert_eq!(
        store.message_origin(relayed).await.unwrap(),
        sams_alone_on_record
    );
    assert_eq!(turn(relayed, talk).await, held);
    // Unrecorded is still only talk, whatever they've been granted.
    assert_eq!(
        turn(relayed, PermissionProfile::WorktreeEdit)
            .await
            .as_deref(),
        Some(TALK_ONLY_CLAIM_REASON)
    );

    // Calling a post bridged doesn't shed who sent it.
    for source in [MessageSource::Discord, MessageSource::GitHub] {
        let bridged = post(&store, "sam", source).await;
        assert_eq!(turn(bridged, talk).await, held);
    }

    // Resolving a blocker of the owner's agent's task is asking for its turn, both ways.
    for release in [false, true] {
        let blocker = task(&store, None).await;
        let next: CreateItem = serde_json::from_value(json!({
            "project_slug": "bridge", "title": "Next", "kind": "task",
            "author_id": "opus-mac", "blocked_by": [blocker]
        }))
        .unwrap();
        let next = store.create_item(next).await.unwrap().id;
        let actor = Some(session("sam", None));
        if release {
            store
                .release_item(ReleaseItem {
                    item_id: blocker,
                    agent_id: "opus-mac".to_string(),
                    next_status: Some(ItemStatus::Closed),
                    force: false,
                    actor,
                    claim_session: None,
                    stale_claim_session: None,
                })
                .await
                .unwrap();
        } else {
            let close = UpdateItem {
                status: Some(ItemStatus::Closed),
                actor,
                ..Default::default()
            };
            store.update_item(&blocker, close).await.unwrap();
        }
        let wakeups = store
            .read_messages(ReadMessagesFilter {
                channel: Some(format!("item:{next}")),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(wakeups.len(), 1);
        assert_eq!(
            store.message_origin(wakeups[0].seq).await.unwrap(),
            sams_alone_on_record
        );
        assert_eq!(turn(wakeups[0].seq, talk).await, held);
    }

    // So is asking for changes, which wakes the author.
    let item_id = pr(&store, 7, None, "opus-mac").await;
    let review = store
        .submit_review(SubmitReview {
            item_id,
            reviewer_id: "sam".to_string(),
            reviewer_model: None,
            head_sha: "a".repeat(40),
            verdict: ReviewVerdict::ChangesRequested,
            summary: "again".to_string(),
            findings: Vec::new(),
            github_comment_url: None,
            from_github_sync: false,
        })
        .await
        .unwrap();
    let external_ref = format!("autopilot-work:rule:creq:{}", review.id);
    let (wake, origin) = hub_post(&store, "bridge", &external_ref).await;
    assert_eq!(origin, sams_alone_on_record);
    assert_eq!(turn(wake, talk).await, held);
}

#[tokio::test]
async fn a_session_is_only_resumed_for_the_people_it_served() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    join(&store, "sam", MemberRole::Contributor).await;
    join(&store, "kim", MemberRole::Contributor).await;
    let turn = async |author: &str, session: &str| {
        session_of_turn(&store, author, "item:a", session).await
    };

    assert_eq!(turn("zane", "s1").await, "s1");
    assert_eq!(turn("zane", "s2").await, "s1");
    // A member doesn't get what the owner's turns read, nor the owner what a member's turn wrote.
    assert_eq!(turn("sam", "s3").await, "s3");
    assert_eq!(turn("sam", "s4").await, "s3");
    assert_eq!(turn("zane", "s5").await, "s5");
    assert_eq!(turn("kim", "s6").await, "s6");
    assert_eq!(turn("sam", "s7").await, "s7");
    // Nobody on record is its own audience.
    assert_eq!(turn("bridge", "s8").await, "s8");
    assert_eq!(turn("bridge", "s9").await, "s8");
    assert_eq!(turn("zane", "s10").await, "s10");
}

#[tokio::test]
async fn a_session_shared_before_the_first_member_is_not_resumed_after() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let turn = async |author: &str, scope: &str, session: &str| {
        session_of_turn(&store, author, scope, session).await
    };

    // Nothing to keep apart yet, so different origins share a session.
    assert_eq!(turn("zane", "item:mixed", "s1").await, "s1");
    assert_eq!(turn("bridge", "item:mixed", "s2").await, "s1");
    assert_eq!(turn("zane", "item:own", "s3").await, "s3");

    join(&store, "sam", MemberRole::Contributor).await;
    assert_eq!(turn("bridge", "item:mixed", "s4").await, "s4");
    assert_eq!(turn("zane", "item:own", "s5").await, "s3");
}

#[tokio::test]
async fn an_overtaken_run_leaves_the_route_alone() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let first = post(&store, "zane", MessageSource::Web).await;
    let first = claim(
        &store,
        "opus-mac",
        "item:a",
        &[first],
        PermissionProfile::ReadReviewReply,
    )
    .await;
    store
        .reset_session_route(&first.route.unwrap().id)
        .await
        .unwrap();
    let second = post(&store, "zane", MessageSource::Web).await;
    let second = claim(
        &store,
        "opus-mac",
        "item:a",
        &[second],
        PermissionProfile::ReadReviewReply,
    )
    .await;

    let claimed = second.route.unwrap();
    let first = first.run.unwrap().id;

    let err = store
        .update_dispatch_run_workspace(UpdateDispatchRunWorkspace {
            run_id: first.clone(),
            cwd: "/tmp/elsewhere".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            clear_session_id: true,
            session_id: Some("old".to_string()),
            expected_agent_id: None,
            expected_worker_id: None,
        })
        .await
        .expect_err("an overtaken run can't move the route");
    assert!(matches!(err, BridgeError::Conflict(_)));

    // Still the second run's: working, with nothing of the first's on it.
    let route = finish(&store, &first, Some("old")).await;
    assert_eq!(route.state, SessionState::Working);
    assert_eq!(route.session_id, claimed.session_id);
    assert_eq!(route.cwd, claimed.cwd);
    assert_eq!(route.turn_count, 0);

    let route = finish(&store, &second.run.unwrap().id, Some("new")).await;
    assert_eq!(route.state, SessionState::Idle);
    assert_eq!(route.session_id, "new");
    assert_eq!(route.turn_count, 1);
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
            expected_worker_id: None,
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

/// Adds PR `number` on `branch`, authored by `author`, and returns its item ID.
async fn pr(store: &SqliteStore, number: u64, branch: Option<&str>, author: &str) -> String {
    let item: CreateItem = serde_json::from_value(json!({
        "project_slug": "bridge", "title": "PR", "kind": "pr", "author_id": author,
        "pr_number": number, "branch": branch
    }))
    .unwrap();
    store.create_item(item).await.unwrap().id
}

/// Adds a task, optionally under `parent_id`, and returns its ID.
async fn task(store: &SqliteStore, parent_id: Option<&str>) -> String {
    let item: CreateItem = serde_json::from_value(json!({
        "project_slug": "bridge", "title": "Task", "kind": "task", "author_id": "opus-mac",
        "parent_id": parent_id
    }))
    .unwrap();
    store.create_item(item).await.unwrap().id
}

/// Whether PR `number`, live on `bridge/opus-mac/<name>`, is delegated work.
async fn delegated(store: &SqliteStore, number: u64, name: &str) -> bool {
    let branch = format!("bridge/opus-mac/{name}");
    store
        .is_delegated_pr("bridge", number, &branch)
        .await
        .unwrap()
}

fn session(agent_id: &str, run_id: Option<String>) -> ActingSession {
    ActingSession {
        agent_id: agent_id.to_string(),
        dispatched: run_id.is_some(),
        run_id,
        in_call: false,
    }
}

/// An edit run for `opus-mac` that `author` started, on the given scope and worktree branch.
async fn edit_run(store: &SqliteStore, author: &str, scope: &str, branch: Option<&str>) -> String {
    let seq = post(store, author, MessageSource::Web).await;
    let outcome = claim_on(
        store,
        "opus-mac",
        scope,
        &[seq],
        PermissionProfile::WorktreeEdit,
        branch,
    )
    .await;
    outcome.run.expect("claimed").id
}

#[tokio::test]
async fn a_hub_without_members_has_no_delegated_work() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    pr(&store, 1, None, "sam-bot").await;
    assert!(!delegated(&store, 1, "one").await);
}

#[tokio::test]
async fn a_pr_is_delegated_when_a_member_is_behind_any_of_its_work() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    store.set_delegation_grant(&sam, "bridge").await.unwrap();

    pr(&store, 1, Some("bridge/opus-mac/one"), "opus-mac").await;
    pr(&store, 2, Some("bridge/opus-mac/two"), "opus-mac").await;
    let third = pr(&store, 3, Some("bridge/opus-mac/three"), "opus-mac").await;
    pr(&store, 4, Some("bridge/opus-mac/four"), "opus-mac").await;
    pr(&store, 5, Some("bridge/opus-mac/five"), "sam-bot").await;
    // The work item names a clean branch, whatever the PR is really on.
    pr(&store, 6, Some("bridge/opus-mac/one"), "opus-mac").await;

    // The owner's own work stays free to auto-merge.
    edit_run(&store, "zane", "channel:a", Some("bridge/opus-mac/one")).await;
    assert!(!delegated(&store, 1, "one").await);

    // A member's run on the branch, or on the task's own scope.
    edit_run(&store, "sam", "channel:b", Some("bridge/opus-mac/two")).await;
    assert!(delegated(&store, 2, "two").await);
    edit_run(&store, "sam", &format!("item:{third}"), None).await;
    assert!(delegated(&store, 3, "three").await);

    // A branch a member's turn pushes, having run somewhere else.
    let owners = edit_run(&store, "zane", "channel:c", None).await;
    store
        .note_delegated_branch(
            "bridge",
            "bridge/opus-mac/four",
            session("opus-mac", Some(owners)),
        )
        .await
        .unwrap();
    assert!(!delegated(&store, 4, "four").await);
    let sams = edit_run(&store, "sam", "channel:d", None).await;
    store
        .note_delegated_branch(
            "bridge",
            "bridge/opus-mac/four",
            session("opus-mac", Some(sams)),
        )
        .await
        .unwrap();
    assert!(delegated(&store, 4, "four").await);

    // A member's agent's PR.
    assert!(delegated(&store, 5, "five").await);
    // The live branch decides, and a PR without one can't be checked.
    assert!(delegated(&store, 6, "two").await);
    assert!(store.is_delegated_pr("bridge", 1, "").await.unwrap());
}

#[tokio::test]
async fn a_downgraded_run_still_counts_for_its_scope() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    store.set_delegation_grant(&sam, "bridge").await.unwrap();

    pr(&store, 1, Some("bridge/opus-mac/one"), "opus-mac").await;
    let second = pr(&store, 2, Some("bridge/opus-mac/two"), "opus-mac").await;
    pr(&store, 3, Some("bridge/opus-mac/three"), "opus-mac").await;
    pr(&store, 4, Some("bridge/opus-mac/four"), "opus-mac").await;
    for (author, scope) in [
        ("sam", "pr:1".to_string()),
        ("sam", format!("item:{second}")),
        // The owner's own run holds nothing back.
        ("zane", "pr:3".to_string()),
    ] {
        let run_id = edit_run(&store, author, &scope, None).await;
        store
            .update_dispatch_run_workspace(UpdateDispatchRunWorkspace {
                run_id,
                cwd: "/tmp".to_string(),
                worktree_branch: None,
                permission_profile: PermissionProfile::ReadReviewReply,
                clear_session_id: false,
                session_id: None,
                expected_agent_id: None,
                expected_worker_id: None,
            })
            .await
            .unwrap();
    }
    assert!(delegated(&store, 1, "one").await);
    assert!(delegated(&store, 2, "two").await);
    assert!(!delegated(&store, 3, "three").await);
    // Neither does a member's run elsewhere.
    assert!(!delegated(&store, 4, "four").await);
}

#[tokio::test]
async fn a_members_run_on_a_parent_task_holds_its_prs() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    store.set_delegation_grant(&sam, "bridge").await.unwrap();

    // PR 1's own item sits under one task; PR 2 only names a subtask of another.
    let first = task(&store, None).await;
    let item: CreateItem = serde_json::from_value(json!({
        "project_slug": "bridge", "title": "PR", "kind": "pr", "author_id": "opus-mac",
        "pr_number": 1, "parent_id": first
    }))
    .unwrap();
    store.create_item(item).await.unwrap();
    let second = task(&store, None).await;
    let subtask = task(&store, Some(&second)).await;
    pr(&store, 2, Some("bridge/opus-mac/two"), "opus-mac").await;
    store
        .record_pr_task_refs("bridge", 2, &[subtask])
        .await
        .unwrap();
    assert!(!delegated(&store, 1, "one").await);
    assert!(!delegated(&store, 2, "two").await);

    edit_run(&store, "sam", &format!("item:{first}"), None).await;
    assert!(delegated(&store, 1, "one").await);
    edit_run(&store, "sam", &format!("item:{second}"), None).await;
    assert!(delegated(&store, 2, "two").await);
}

#[tokio::test]
async fn approvals_from_members_or_their_turns_are_set_aside() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    store.set_delegation_grant(&sam, "bridge").await.unwrap();
    let item_id = pr(&store, 1, Some("bridge/opus-mac/one"), "opus-mac").await;
    let sams = edit_run(&store, "sam", "channel:a", None).await;

    store
        .note_delegated_review(&item_id, "ABC", "Neon-Mac", session("opus-mac", Some(sams)))
        .await
        .unwrap();
    store
        .note_delegated_review(&item_id, "abc", "gem-mac", session("gem-mac", None))
        .await
        .unwrap();
    for reviewer_id in ["sam-bot", "gem-mac"] {
        store
            .submit_review(SubmitReview {
                item_id: item_id.clone(),
                reviewer_id: reviewer_id.to_string(),
                reviewer_model: None,
                head_sha: "abc".to_string(),
                verdict: ReviewVerdict::Approved,
                summary: "lgtm".to_string(),
                findings: Vec::new(),
                github_comment_url: None,
                from_github_sync: false,
            })
            .await
            .unwrap();
    }

    let mut set_aside = store.disqualified_approvers(&item_id, "abc").await.unwrap();
    set_aside.sort();
    assert_eq!(set_aside, ["neon-mac", "sam-bot"]);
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

#[tokio::test]
async fn a_members_agents_take_work_from_whoever_the_member_allows() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    let kim = join_by_invite(&store, "kim").await;
    let lend = async |grantee: &str| {
        store
            .set_member_work_grant(&sam, grantee, "bridge")
            .await
            .unwrap();
    };

    assert!(works(&store, "sam-bot", "a", &["sam"]).await);
    assert!(!works(&store, "sam-bot", "b", &["zane"]).await);
    assert!(!works(&store, "sam-bot", "c", &["kim"]).await);

    // Each grant is for one person, and everyone behind the work needs one.
    lend(HUB_OWNER_GRANTEE).await;
    assert!(works(&store, "sam-bot", "d", &["zane"]).await);
    assert!(works(&store, "sam-bot", "e", &["zane", "sam"]).await);
    assert!(!works(&store, "sam-bot", "f", &["zane", "kim"]).await);
    lend(&kim).await;
    assert!(works(&store, "sam-bot", "g", &["zane", "kim"]).await);
    // Sam's grant says nothing about the hub owner's agents, or Kim's.
    assert!(!works(&store, "opus-mac", "h", &["sam"]).await);
    assert!(!works(&store, "kim-bot", "i", &["zane"]).await);

    assert!(
        store
            .remove_member_work_grant(&sam, HUB_OWNER_GRANTEE, "bridge")
            .await
            .unwrap()
    );
    assert!(
        !store
            .remove_member_work_grant(&sam, HUB_OWNER_GRANTEE, "bridge")
            .await
            .unwrap()
    );
    assert!(!works(&store, "sam-bot", "j", &["zane"]).await);

    // Demotion suspends a grant, and leaving the project removes it.
    let role = async |role| {
        store
            .set_project_membership(&kim, "bridge", role)
            .await
            .unwrap();
    };
    let grantees = async || store.list_work_grantee_handles(&sam).await.unwrap();
    assert_eq!(grantees().await, ["kim"]);
    // Whichever side is demoted.
    for member in [&sam, &kim] {
        store
            .set_project_membership(member, "bridge", MemberRole::Viewer)
            .await
            .unwrap();
        assert_eq!(grantees().await, Vec::<String>::new());
        store
            .set_project_membership(member, "bridge", MemberRole::Contributor)
            .await
            .unwrap();
        assert_eq!(grantees().await, ["kim"]);
    }
    role(MemberRole::Viewer).await;
    assert!(!works(&store, "sam-bot", "k", &["kim"]).await);
    assert!(
        store
            .set_member_work_grant(&sam, &kim, "bridge")
            .await
            .is_err()
    );
    store
        .remove_project_membership(&kim, "bridge")
        .await
        .unwrap();
    role(MemberRole::Contributor).await;
    assert!(!works(&store, "sam-bot", "l", &["kim"]).await);

    lend(&kim).await;
    store.revoke_member(&kim).await.unwrap();
    assert_eq!(
        store.list_member_work_grants(&sam).await.unwrap(),
        Vec::<MemberWorkGrant>::new()
    );
    for nobody in [sam.as_str(), kim.as_str(), "someone"] {
        assert!(
            store
                .set_member_work_grant(&sam, nobody, "bridge")
                .await
                .is_err(),
            "{nobody}"
        );
    }
}

async fn another_project(store: &SqliteStore, slug: &str, repo: Option<&str>) {
    let input: UpsertProject =
        serde_json::from_value(json!({ "slug": slug, "name": slug, "repo": repo })).unwrap();
    store.upsert_project(input).await.unwrap();
}

/// Posts as the hub itself and returns the message's seq and recorded origin.
async fn hub_post(store: &SqliteStore, project: &str, external_ref: &str) -> (i64, Option<Origin>) {
    let seq = store
        .post_message(PostMessage {
            project_slug: project.to_string(),
            channel: "general".to_string(),
            author_id: "bridge".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "@opus-mac next".to_string(),
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: Some(external_ref.to_string()),
        })
        .await
        .unwrap()
        .seq;
    (seq, store.message_origin(seq).await.unwrap())
}

#[tokio::test]
async fn hub_messages_are_the_owners_where_no_member_has_been() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    another_project(&store, "solo", None).await;
    join(&store, "sam", MemberRole::Contributor).await;
    let owner = Some(Origin::owner());

    assert_eq!(
        hub_post(&store, "solo", "autopilot-work:a:1").await.1,
        owner
    );
    assert_eq!(
        hub_post(&store, "bridge", "autopilot-work:a:2").await.1,
        None
    );
    // Reports and alerts can quote other projects.
    assert_eq!(
        hub_post(&store, "solo", "daily-report:solo:1").await.1,
        None
    );
    assert_eq!(hub_post(&store, "solo", "health-alert:1").await.1, None);

    // A blocker closing wakes the next task's owner.
    let item = |title: &str, blocked_by: &[String]| -> CreateItem {
        serde_json::from_value(json!({
            "project_slug": "solo", "title": title, "kind": "task",
            "author_id": "opus-mac", "blocked_by": blocked_by
        }))
        .unwrap()
    };
    let blocker = store.create_item(item("first", &[])).await.unwrap();
    let next = store
        .create_item(item("second", std::slice::from_ref(&blocker.id)))
        .await
        .unwrap();
    let close = serde_json::from_value(json!({ "status": "closed" })).unwrap();
    store.update_item(&blocker.id, close).await.unwrap();
    let wakeups = store
        .read_messages(ReadMessagesFilter {
            channel: Some(format!("item:{}", next.id)),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(wakeups.len(), 1);
    assert_eq!(store.message_origin(wakeups[0].seq).await.unwrap(), owner);
}

#[tokio::test]
async fn a_work_queue_handout_is_the_owners_until_a_member_joins() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let item: CreateItem = serde_json::from_value(json!({
        "project_slug": "bridge", "title": "first", "kind": "task",
        "author_id": "opus-mac", "status": "ready"
    }))
    .unwrap();
    let item = store.create_item(item).await.unwrap();
    let shift = store
        .start_work_queue_shift("bridge", "2999-01-01T00:00:00Z", "zane")
        .await
        .unwrap();
    let handout = store
        .hand_out_task(HandOutTask {
            shift_id: shift.id,
            item_id: item.id,
            agent_id: "opus-mac".to_string(),
            lease_secs: 600,
            allow_milestone_auto_drive: false,
            allow_goal_auto_drive: false,
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store.message_origin(handout.message_seq).await.unwrap(),
        Some(Origin::owner())
    );

    join(&store, "sam", MemberRole::Contributor).await;
    assert_eq!(
        store.message_origin(handout.message_seq).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_project_once_shared_stays_shared() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    another_project(&store, "solo", Some("acme/app")).await;
    another_project(&store, "twin", Some("Acme/App")).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;

    let (earlier, origin) = hub_post(&store, "solo", "autopilot:a:1").await;
    assert_eq!(origin, Some(Origin::owner()));
    let (twins, _) = hub_post(&store, "twin", "autopilot:a:2").await;

    store
        .set_project_membership(&sam, "solo", MemberRole::Viewer)
        .await
        .unwrap();
    // Whatever waits to be picked up there could now be read with a member's edits in it.
    assert_eq!(store.message_origin(earlier).await.unwrap(), None);
    assert_eq!(store.message_origin(twins).await.unwrap(), None);

    store.remove_project_membership(&sam, "solo").await.unwrap();
    assert_eq!(hub_post(&store, "solo", "autopilot:a:3").await.1, None);
    assert_eq!(hub_post(&store, "twin", "autopilot:a:4").await.1, None);
}

#[tokio::test]
async fn repointing_a_repository_keeps_shared_work_shared() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    another_project(&store, "shared", Some("acme/app")).await;
    another_project(&store, "twin", Some(" Acme/App ")).await;
    another_project(&store, "solo", None).await;
    another_project(&store, "blank", Some("  ")).await;
    another_project(&store, "empty", Some("")).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    let owner = Some(Origin::owner());

    let (waiting, origin) = hub_post(&store, "solo", "autopilot:a:1").await;
    assert_eq!(origin, owner);
    store
        .set_project_membership(&sam, "shared", MemberRole::Contributor)
        .await
        .unwrap();
    // Blank repositories don't join projects together.
    assert_eq!(hub_post(&store, "blank", "autopilot:a:2").await.1, owner);
    assert_eq!(hub_post(&store, "empty", "autopilot:a:3").await.1, owner);

    // Moving the shared project elsewhere doesn't make its old twin the owner's alone again.
    another_project(&store, "shared", Some("acme/other")).await;
    assert_eq!(hub_post(&store, "twin", "autopilot:a:4").await.1, None);

    // Pointing a project at either repository shares it, including what already waits there.
    assert_eq!(store.message_origin(waiting).await.unwrap(), owner);
    another_project(&store, "solo", Some("ACME/app")).await;
    assert_eq!(store.message_origin(waiting).await.unwrap(), None);
    assert_eq!(hub_post(&store, "solo", "autopilot:a:5").await.1, None);
    another_project(&store, "late", Some("\tacme/other\n")).await;
    assert_eq!(hub_post(&store, "late", "autopilot:a:6").await.1, None);
    // Slugs match however they're cased.
    assert_eq!(hub_post(&store, "Shared", "autopilot:a:7").await.1, None);
}

#[tokio::test]
async fn projects_without_a_repo_share_the_hubs_default() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    another_project(&store, "shared", Some("acme/app")).await;
    another_project(&store, "solo", None).await;
    another_project(&store, "own", Some("acme/own")).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    store
        .set_project_membership(&sam, "shared", MemberRole::Contributor)
        .await
        .unwrap();

    let (waiting, origin) = hub_post(&store, "solo", "autopilot:a:1").await;
    assert_eq!(origin, Some(Origin::owner()));
    store
        .set_default_repo(Some("Acme/App".to_string()))
        .await
        .unwrap();
    assert_eq!(store.message_origin(waiting).await.unwrap(), None);
    assert_eq!(hub_post(&store, "solo", "autopilot:a:2").await.1, None);
    assert_eq!(
        hub_post(&store, "own", "autopilot:a:3").await.1,
        Some(Origin::owner())
    );
}

#[tokio::test]
async fn projects_on_one_checkout_are_shared_together() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let checkout = |slug: &str, paths: &[&str]| -> UpsertProject {
        serde_json::from_value(json!({ "slug": slug, "name": slug, "codepaths": paths })).unwrap()
    };
    let url = "https://github.com/acme/app";
    for (slug, paths) in [
        ("shared", vec!["/work/app", url]),
        ("twin", vec!["/work/app/"]),
        ("linked", vec![url, "work/app"]),
        ("moved", vec!["/work/other"]),
    ] {
        store.upsert_project(checkout(slug, &paths)).await.unwrap();
    }
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    store
        .set_project_membership(&sam, "shared", MemberRole::Contributor)
        .await
        .unwrap();

    assert_eq!(hub_post(&store, "twin", "autopilot:a:1").await.1, None);
    // URLs and relative paths aren't checkouts.
    assert_eq!(
        hub_post(&store, "linked", "autopilot:a:2").await.1,
        Some(Origin::owner())
    );
    let (waiting, origin) = hub_post(&store, "moved", "autopilot:a:3").await;
    assert_eq!(origin, Some(Origin::owner()));
    store
        .upsert_project(checkout("moved", &["/work/app"]))
        .await
        .unwrap();
    assert_eq!(store.message_origin(waiting).await.unwrap(), None);
}

#[tokio::test]
async fn upgrading_remembers_members_who_were_already_removed() {
    let dir = std::env::temp_dir().join(format!("bridge-shared-{}", std::process::id()));
    let path = dir.join("bridge.db");
    let store = SqliteStore::open(&path).unwrap();
    project(&store).await;
    another_project(&store, "solo", None).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;
    post(&store, "sam", MessageSource::Web).await;
    store
        .remove_project_membership(&sam, "bridge")
        .await
        .unwrap();
    drop(store);

    // A database from before shared projects were recorded.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DELETE FROM shared_projects; DELETE FROM shared_places;")
        .unwrap();
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(hub_post(&store, "bridge", "autopilot:a:1").await.1, None);
    assert_eq!(
        hub_post(&store, "solo", "autopilot:a:2").await.1,
        Some(Origin::owner())
    );
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

async fn create_test_milestone(
    store: &SqliteStore,
    title: &str,
    status: MilestoneStatus,
    auto_drive: bool,
) -> bridge_core::Milestone {
    store
        .create_milestone(CreateMilestone {
            project_slug: "bridge".to_string(),
            title: title.to_string(),
            description: String::new(),
            status: Some(status),
            target_date: None,
            sort_order: None,
            auto_drive,
            created_by: "owner".to_string(),
        })
        .await
        .unwrap()
}

async fn create_milestone_task(
    store: &SqliteStore,
    title: &str,
    author_id: &str,
    milestone_id: Option<&str>,
) -> bridge_core::WorkItem {
    let input: CreateItem = serde_json::from_value(json!({
        "project_slug": "bridge",
        "title": title,
        "kind": "task",
        "author_id": author_id,
        "status": "ready",
        "milestone_id": milestone_id,
    }))
    .unwrap();
    store.create_item(input).await.unwrap()
}

async fn try_auto_handout(
    store: &SqliteStore,
    shift_id: &str,
    item_id: &str,
    allow_milestone_auto_drive: bool,
) -> Option<bridge_core::WorkQueueHandout> {
    store
        .hand_out_task(HandOutTask {
            shift_id: shift_id.to_string(),
            item_id: item_id.to_string(),
            agent_id: "opus-mac".to_string(),
            lease_secs: 600,
            allow_milestone_auto_drive,
            allow_goal_auto_drive: false,
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn milestone_auto_drive_handout_rejects_non_auto_drive_or_invalid_targets() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;

    let active_auto =
        create_test_milestone(&store, "Auto Milestone", MilestoneStatus::Active, true).await;
    let active_manual =
        create_test_milestone(&store, "Manual Milestone", MilestoneStatus::Active, false).await;
    let planned_auto =
        create_test_milestone(&store, "Planned Milestone", MilestoneStatus::Planned, true).await;

    let auto_item =
        create_milestone_task(&store, "Auto task", "owner", Some(&active_auto.id)).await;
    let manual_item =
        create_milestone_task(&store, "Manual task", "owner", Some(&active_manual.id)).await;
    let planned_item =
        create_milestone_task(&store, "Planned task", "owner", Some(&planned_auto.id)).await;
    let unscheduled_item = create_milestone_task(&store, "Unscheduled task", "owner", None).await;

    let expected_shift = milestone_auto_drive_shift_id(&active_auto.id);
    assert!(
        try_auto_handout(&store, &expected_shift, &auto_item.id, false)
            .await
            .is_none()
    );
    for (item_id, shift_id) in [
        (
            &manual_item.id,
            milestone_auto_drive_shift_id(&active_manual.id),
        ),
        (
            &planned_item.id,
            milestone_auto_drive_shift_id(&planned_auto.id),
        ),
        (&unscheduled_item.id, String::new()),
        (&auto_item.id, "milestone:wrong-id".to_string()),
    ] {
        assert!(
            try_auto_handout(&store, &shift_id, item_id, true)
                .await
                .is_none()
        );
    }
}

#[tokio::test]
async fn milestone_auto_drive_handout_creates_settleable_row_and_enforces_caps() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;

    let active_auto =
        create_test_milestone(&store, "Ship @all Milestone", MilestoneStatus::Active, true).await;
    let auto_item =
        create_milestone_task(&store, "Auto @all task", "owner", Some(&active_auto.id)).await;
    let expected_shift = milestone_auto_drive_shift_id(&active_auto.id);

    // Valid milestone auto_drive handout creates a real work_queue_handouts row, claims the item,
    // and posts a defanged work-queue:<handout_id> wakeup message.
    let h1 = try_auto_handout(&store, &expected_shift, &auto_item.id, true)
        .await
        .expect("milestone auto_drive handout created");
    assert_eq!(h1.shift_id, expected_shift);
    assert_eq!(h1.state, HandoutState::Open);
    let claimed = store.get_item(&auto_item.id).await.unwrap().unwrap();
    assert_eq!(claimed.status, ItemStatus::InProgress);
    assert_eq!(claimed.assignee_id.as_deref(), Some("opus-mac"));
    assert_eq!(
        claimed.lease_note.as_deref(),
        Some("Handed out by milestone auto-drive")
    );

    let msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("item:{}", auto_item.id)),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].seq, h1.message_seq);
    assert_eq!(
        msgs[0].external_ref.as_deref(),
        Some(format!("{WORK_QUEUE_EXTERNAL_REF_PREFIX}{}", h1.id).as_str())
    );
    assert_eq!(msgs[0].mentions, vec!["opus-mac".to_string()]);
    assert_eq!(
        store.message_origin(h1.message_seq).await.unwrap(),
        Some(Origin::owner())
    );
    assert_eq!(
        store
            .list_work_queue_handouts(None, None)
            .await
            .unwrap()
            .len(),
        1
    );

    // Settling via close_work_queue_handout(Returned, release=true) releases back to Ready,
    // allowing up to MAX_RETURNS (2) retries (3 total attempts) before capping out.
    let close_returned = |id: String| CloseHandout {
        id,
        state: HandoutState::Returned,
        note: Some("turn never started".to_string()),
        release: true,
    };
    store
        .close_work_queue_handout(close_returned(h1.id))
        .await
        .unwrap();
    let released = store.get_item(&auto_item.id).await.unwrap().unwrap();
    assert_eq!(released.status, ItemStatus::Ready);
    assert_eq!(released.assignee_id, None);

    for _ in 0..2 {
        let retry = try_auto_handout(&store, "", &auto_item.id, true)
            .await
            .expect("retry handout within MAX_RETURNS");
        assert_eq!(retry.shift_id, expected_shift);
        store
            .close_work_queue_handout(close_returned(retry.id))
            .await
            .unwrap();
    }
    assert!(
        try_auto_handout(&store, &expected_shift, &auto_item.id, true)
            .await
            .is_none(),
        "exceeding MAX_RETURNS must stop re-handing out the task"
    );
}

#[tokio::test]
async fn milestone_auto_drive_handout_enforces_delegation_and_origin_on_shared_project() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    let sam = join(&store, "sam", MemberRole::Contributor).await;

    let ms =
        create_test_milestone(&store, "Shared Auto-Drive", MilestoneStatus::Active, true).await;
    let sam_task = create_milestone_task(&store, "Member task", "sam", Some(&ms.id)).await;
    let owner_task = create_milestone_task(&store, "Owner task", "owner", Some(&ms.id)).await;
    let shift_id = milestone_auto_drive_shift_id(&ms.id);

    // On a hub with members, owner's agent must be opted in first.
    assert!(
        try_auto_handout(&store, &shift_id, &owner_task.id, true)
            .await
            .is_none()
    );
    store
        .set_work_queue_agent_opt_in("bridge", "opus-mac", true, "owner", None)
        .await
        .unwrap();

    // Without a delegation grant for `sam`, owner's agent MUST NOT claim `sam`'s task or post.
    assert!(
        try_auto_handout(&store, &shift_id, &sam_task.id, true)
            .await
            .is_none()
    );
    assert_eq!(
        store.get_item(&sam_task.id).await.unwrap().unwrap().status,
        ItemStatus::Ready
    );
    assert_eq!(
        store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("bridge".to_string()),
                channel: Some(format!("item:{}", sam_task.id)),
                ..Default::default()
            })
            .await
            .unwrap()
            .len(),
        0
    );

    // Owner's own task succeeds on the shared project with explicit Owner origin so
    // WorktreeEdit dispatch is NOT refused as talk-only.
    let owner_handout = try_auto_handout(&store, &shift_id, &owner_task.id, true)
        .await
        .expect("owner task handed out on shared project");
    assert_eq!(
        store
            .message_origin(owner_handout.message_seq)
            .await
            .unwrap(),
        Some(Origin::owner())
    );

    // Once the owner grants delegation to `sam`, `sam`'s task succeeds with explicit origin
    // naming both `sam` and the hub owner (never None / unrecorded).
    store.set_delegation_grant(&sam, "bridge").await.unwrap();
    let sam_handout = try_auto_handout(&store, &shift_id, &sam_task.id, true)
        .await
        .expect("delegated member task handed out");
    assert_eq!(
        store.message_origin(sam_handout.message_seq).await.unwrap(),
        Some(Origin {
            member_ids: std::collections::BTreeSet::from([sam]),
            and_owner: true,
            unrecorded: false,
        })
    );
}

#[tokio::test]
async fn goal_wakeup_refs_stamp_owner_origin_on_unshared_project_with_members() {
    let store = SqliteStore::open_in_memory().unwrap();
    project(&store).await;
    another_project(&store, "owner-solo", Some("acme/solo")).await;
    let _sam = join(&store, "sam", MemberRole::Contributor).await;

    for (idx, prefix) in [
        GOAL_PLAN_EXTERNAL_REF_PREFIX,
        GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX,
        GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX,
        GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX,
    ]
    .iter()
    .enumerate()
    {
        let solo_ref = format!("{prefix}solo-{idx}");
        let (solo_seq, solo_origin) = hub_post(&store, "owner-solo", &solo_ref).await;
        assert_eq!(
            solo_origin,
            Some(Origin::owner()),
            "{prefix} on unshared owner project must stamp Origin::owner()"
        );
        // Verify WorktreeEdit dispatch claim succeeds on unshared owner project.
        let outcome = store
            .claim_dispatch(ClaimDispatch {
                agent_id: "owner-bot".to_string(),
                project_slug: "owner-solo".to_string(),
                scope_key: "general".to_string(),
                reply_channel: "general".to_string(),
                runtime: "mock".to_string(),
                cwd: "/tmp".to_string(),
                worktree_branch: Some(format!("goal/solo-{idx}")),
                permission_profile: PermissionProfile::WorktreeEdit,
                preassigned_session_id: None,
                trigger_seq: solo_seq,
                trigger_source: MessageSource::System,
                trigger_author_id: "bridge".to_string(),
                trigger_author_role: Some(AgentRole::Agent),
                coalesced_seqs: Vec::new(),
                worker_id: format!("w-{idx}"),
                force_rotate: false,
                streams_events: false,
            })
            .await
            .unwrap();
        assert!(
            outcome.claimed,
            "WorktreeEdit claim must be permitted for {prefix} on unshared project: {outcome:?}"
        );
        if let Some(run) = outcome.run {
            store
                .complete_dispatch_run(CompleteDispatchRun {
                    run_id: run.id,
                    run_state: bridge_core::DispatchRunState::Succeeded,
                    session_state: SessionState::Idle,
                    session_id: None,
                    clear_session_id: false,
                    last_dispatched_seq: Some(solo_seq),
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

        // Shared project still stays fail-closed (Origin = None).
        let shared_ref = format!("{prefix}shared-{idx}");
        let (_, shared_origin) = hub_post(&store, "bridge", &shared_ref).await;
        assert_eq!(
            shared_origin, None,
            "{prefix} on shared project must not stamp Origin::owner()"
        );
    }
}
