//! Blocker wakeups: resolving the last open blocker pings the dependent item's owner once.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::assert_is_empty)]

use bridge_core::{
    AgentRole, BridgeStore, ClaimDispatch, ClaimItem, CreateItem, HubEvent, ItemKind, ItemStatus,
    Message, MessageSource, PermissionProfile, Priority, ReadMessagesFilter, ReleaseItem,
    SYSTEM_AUTHOR_ID, UpdateItem, UpsertProject, WorkItem,
};
use bridge_store::SqliteStore;

fn task(title: &str, author: &str, blocked_by: Vec<String>) -> CreateItem {
    CreateItem {
        project_slug: "bridge".to_string(),
        external_id: None,
        title: title.to_string(),
        kind: ItemKind::Task,
        status: Some(ItemStatus::InProgress),
        priority: Priority::P1,
        description: String::new(),
        author_id: author.to_string(),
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
    }
}

async fn set_status(store: &SqliteStore, item: &WorkItem, status: ItemStatus) {
    store
        .update_item(
            &item.id,
            UpdateItem {
                status: Some(status),
                ..Default::default()
            },
        )
        .await
        .expect("update status");
}

async fn item_messages(store: &SqliteStore, item: &WorkItem) -> Vec<Message> {
    store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("item:{}", item.id)),
            ..Default::default()
        })
        .await
        .expect("read item messages")
}

#[tokio::test]
async fn last_blocker_closing_wakes_claim_holder_exactly_once() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut events = store.subscribe();

    let a = store
        .create_item(task("Server half", "opus-mac", Vec::new()))
        .await
        .unwrap();
    let b = store
        .create_item(task("Schema RFC", "opus-mac", Vec::new()))
        .await
        .unwrap();
    let c = store
        .create_item(task("App half", "zane", vec![a.id.clone(), b.id.clone()]))
        .await
        .unwrap();
    store
        .claim_item(ClaimItem {
            item_id: c.id.clone(),
            agent_id: "neon-mac".to_string(),
            lease_secs: None,
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .unwrap();

    // One of two blockers closes: no ping yet.
    set_status(&store, &a, ItemStatus::Merged).await;
    assert!(item_messages(&store, &c).await.is_empty());

    // The last blocker closes: exactly one ping to the claim holder.
    set_status(&store, &b, ItemStatus::Closed).await;
    let msgs = item_messages(&store, &c).await;
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    let wake = &msgs[0];
    assert_eq!(wake.author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(wake.source, MessageSource::System);
    assert_eq!(wake.mentions, vec!["neon-mac".to_string()]);
    assert!(wake.body.contains("[Unblocked] App half"), "{}", wake.body);
    assert!(wake.body.contains("Schema RFC"), "{}", wake.body);

    // The wakeup was broadcast over the event bus.
    let mut saw_broadcast = false;
    while let Ok(event) = events.try_recv() {
        if let HubEvent::MessagePosted(m) = event
            && m.seq == wake.seq
        {
            saw_broadcast = true;
        }
    }
    assert!(saw_broadcast, "wakeup must be broadcast as MessagePosted");

    // Reopening and re-closing the same blocker doesn't ping again.
    set_status(&store, &b, ItemStatus::InProgress).await;
    set_status(&store, &b, ItemStatus::Closed).await;
    assert_eq!(item_messages(&store, &c).await.len(), 1);
}

#[tokio::test]
async fn release_with_closed_status_wakes_author_of_unclaimed_dependent() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let blocker = store
        .create_item(task("Blocker", "opus-mac", Vec::new()))
        .await
        .unwrap();
    let done = store
        .create_item(task("Already done", "zane", vec![blocker.id.clone()]))
        .await;
    let done = done.unwrap();
    set_status(&store, &done, ItemStatus::Closed).await;
    let open = store
        .create_item(task("Still open", "neon-mac", vec![blocker.id.clone()]))
        .await
        .unwrap();
    store
        .claim_item(ClaimItem {
            item_id: blocker.id.clone(),
            agent_id: "opus-mac".to_string(),
            lease_secs: None,
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .unwrap();

    store
        .release_item(ReleaseItem {
            item_id: blocker.id.clone(),
            agent_id: "opus-mac".to_string(),
            next_status: Some(ItemStatus::Closed),
            force: false,
            actor: None,
            claim_session: None,
            stale_claim_session: None,
        })
        .await
        .unwrap();

    // Unclaimed dependent -> its author is pinged.
    let msgs = item_messages(&store, &open).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].mentions, vec!["neon-mac".to_string()]);
    // Dependents that are already resolved are never pinged.
    assert!(item_messages(&store, &done).await.is_empty());
}

#[tokio::test]
async fn non_resolving_updates_never_wake() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let blocker = store
        .create_item(task("Blocker", "opus-mac", Vec::new()))
        .await
        .unwrap();
    let dep = store
        .create_item(task("Dependent", "neon-mac", vec![blocker.id.clone()]))
        .await
        .unwrap();
    set_status(&store, &blocker, ItemStatus::InReview).await;
    set_status(&store, &blocker, ItemStatus::Approved).await;
    assert!(item_messages(&store, &dep).await.is_empty());
}

#[tokio::test]
async fn mentions_in_titles_are_defanged_and_wakeup_refs_are_reserved() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let blocker = store
        .create_item(task("Ask @neon-mac about it", "opus-mac", Vec::new()))
        .await
        .unwrap();
    let dependent = store
        .create_item(task(
            "Ping @zane later",
            "opus-mac",
            vec![blocker.id.clone()],
        ))
        .await
        .unwrap();

    // A client cannot squat on reserved `wakeup:`, `autopilot*:` or `daily-report:` refs.
    for reserved_ref in [
        format!("wakeup:{}:{}", dependent.id, blocker.id),
        "autopilot:rule-1:creq:1".to_string(),
        "autopilot-work:rule-1:creq:1".to_string(),
        "autopilot-health:rule-1:sched:1".to_string(),
        "daily-report:bridge:2026-12-28".to_string(),
    ] {
        let squat = store
            .post_message(bridge_core::PostMessage {
                project_slug: "bridge".to_string(),
                channel: format!("item:{}", dependent.id),
                author_id: "neon-mac".to_string(),
                author_display: None,
                author_role: None,
                body: "squatting".to_string(),
                mentions: Vec::new(),
                source: MessageSource::Mcp,
                external_ref: Some(reserved_ref.clone()),
            })
            .await;
        assert!(
            squat.is_err(),
            "{reserved_ref} external_ref must be reserved for hub system messages"
        );
    }

    set_status(&store, &blocker, ItemStatus::Closed).await;
    let msgs = item_messages(&store, &dependent).await;
    assert_eq!(msgs.len(), 1);
    let wake = &msgs[0];
    assert!(wake.body.starts_with("@opus-mac [Unblocked]"));
    assert!(wake.body.contains("@\u{200B}neon-mac"), "{}", wake.body);
    assert!(wake.body.contains("@\u{200B}zane"), "{}", wake.body);
    assert!(
        !wake.mentions.iter().any(|m| m == "neon-mac" || m == "zane"),
        "titles must not ping: {:?}",
        wake.mentions
    );
}

#[tokio::test]
async fn blocked_dependent_auto_transitions_to_ready_when_last_blocker_resolves() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut events = store.subscribe();

    let upstream = store
        .create_item(task("Daily report", "opus-mac", Vec::new()))
        .await
        .unwrap();
    let mut middle_input = task("Health watchdog", "opus-mac", vec![upstream.id.clone()]);
    middle_input.status = Some(ItemStatus::Blocked);
    let middle = store.create_item(middle_input).await.unwrap();

    let mut leaf_input = task("Work queue", "opus-mac", vec![middle.id.clone()]);
    leaf_input.status = Some(ItemStatus::Blocked);
    let leaf = store.create_item(leaf_input).await.unwrap();

    // Resolving `upstream` automatically unblocks `middle` (Blocked -> Ready) while `leaf` stays
    // Blocked because `middle` is still open.
    set_status(&store, &upstream, ItemStatus::Merged).await;

    let refreshed_middle = store.get_item(&middle.id).await.unwrap().unwrap();
    let refreshed_leaf = store.get_item(&leaf.id).await.unwrap().unwrap();
    assert_eq!(refreshed_middle.status, ItemStatus::Ready);
    assert_eq!(refreshed_leaf.status, ItemStatus::Blocked);

    let mut saw_middle_updated = false;
    while let Ok(ev) = events.try_recv() {
        if let HubEvent::ItemUpdated(it) = ev
            && it.id == middle.id
            && it.status == ItemStatus::Ready
        {
            saw_middle_updated = true;
        }
    }
    assert!(
        saw_middle_updated,
        "unblocked dependent must emit ItemUpdated(Ready)"
    );
}

fn claim_route(agent: &str, scope_item: &WorkItem, wt_branch: &str, seq: i64) -> ClaimDispatch {
    ClaimDispatch {
        agent_id: agent.to_string(),
        project_slug: "bridge".to_string(),
        scope_key: format!("item:{}", scope_item.id),
        reply_channel: format!("item:{}", scope_item.id),
        runtime: "mock".to_string(),
        cwd: "/tmp/repo".to_string(),
        worktree_branch: Some(wt_branch.to_string()),
        permission_profile: PermissionProfile::WorktreeEdit,
        preassigned_session_id: None,
        trigger_seq: seq,
        trigger_source: MessageSource::Web,
        trigger_author_id: "zane".to_string(),
        trigger_author_role: Some(AgentRole::Admin),
        coalesced_seqs: Vec::new(),
        worker_id: "worker-1".to_string(),
        force_rotate: false,
        streams_events: false,
    }
}

async fn make_pr_item(
    store: &SqliteStore,
    title: &str,
    pr_number: u64,
    branch: &str,
    sha: &str,
    parent_id: Option<String>,
) -> WorkItem {
    let mut input = task(title, "opus-mac", Vec::new());
    input.kind = ItemKind::Pr;
    input.pr_number = Some(pr_number);
    input.branch = Some(branch.to_string());
    input.head_sha = Some(sha.to_string());
    input.parent_id = parent_id;
    input.from_github_sync = true;
    store.create_item(input).await.unwrap()
}

async fn trigger_conflict(store: &SqliteStore, item: &WorkItem) {
    store
        .update_item(
            &item.id,
            UpdateItem {
                has_conflicts: Some(true),
                wake_author_on_conflicts: true,
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn conflict_wakeup_routes_to_branch_owning_item_route_and_falls_back_when_closed() {
    let store = SqliteStore::open_in_memory().expect("open store");
    store
        .upsert_project(UpsertProject {
            slug: "bridge".to_string(),
            name: "Bridge".to_string(),
            repo: Some("org/bridge".to_string()),
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .unwrap();

    let branch = "bridge/opus-mac/item-conflict-fix";
    let parent_task = store
        .create_item(task("Parent task owning branch", "opus-mac", Vec::new()))
        .await
        .unwrap();
    let other_task = store
        .create_item(task("Competing task on branch", "neon-mac", Vec::new()))
        .await
        .unwrap();
    let case_mismatch_task = store
        .create_item(task("Different case branch", "opus-mac", Vec::new()))
        .await
        .unwrap();

    store
        .claim_dispatch(claim_route("neon-mac", &other_task, branch, 1))
        .await
        .unwrap();
    store
        .claim_dispatch(claim_route("opus-mac", &parent_task, branch, 2))
        .await
        .unwrap();
    store
        .claim_dispatch(claim_route(
            "opus-mac",
            &case_mismatch_task,
            "BRIDGE/OPUS-MAC/ITEM-CONFLICT-FIX",
            3,
        ))
        .await
        .unwrap();

    let pr_item = make_pr_item(
        &store,
        "PR #77 fix conflicts",
        77,
        branch,
        "1111111111111111111111111111111111111111",
        Some(parent_task.id.clone()),
    )
    .await;
    trigger_conflict(&store, &pr_item).await;

    // Wakeup must land in `item:<parent_task.id>`, NOT `item:<pr_item.id>` or `item:<other_task.id>`.
    let parent_msgs = item_messages(&store, &parent_task).await;
    assert_eq!(parent_msgs.len(), 1, "{parent_msgs:?}");
    let wake = &parent_msgs[0];
    assert_eq!(wake.author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(wake.source, MessageSource::System);
    assert_eq!(wake.mentions, vec!["opus-mac".to_string()]);
    assert!(wake.body.contains("[Conflicts] PR #77"), "{}", wake.body);
    assert!(wake.body.contains(&pr_item.id), "{}", wake.body);
    assert!(item_messages(&store, &pr_item).await.is_empty());
    assert!(item_messages(&store, &other_task).await.is_empty());

    // Close both open matching owners; only the case-mismatched route remains open.
    // A new conflicting PR on `branch` must fall back to its own `item:<fallback_pr.id>`.
    set_status(&store, &parent_task, ItemStatus::Merged).await;
    set_status(&store, &other_task, ItemStatus::Closed).await;

    let fallback_pr = make_pr_item(
        &store,
        "PR #78 fallback conflict",
        78,
        branch,
        "2222222222222222222222222222222222222222",
        None,
    )
    .await;
    trigger_conflict(&store, &fallback_pr).await;

    let fallback_msgs = item_messages(&store, &fallback_pr).await;
    assert_eq!(fallback_msgs.len(), 1, "{fallback_msgs:?}");
    assert!(fallback_msgs[0].body.contains("[Conflicts] PR #78"));
    assert!(item_messages(&store, &case_mismatch_task).await.is_empty());
}
