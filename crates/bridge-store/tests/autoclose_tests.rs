//! Parent task auto-completion: resolving the last open child PR/subtask automatically marks the
//! parent work item `Merged`, releases its claim lease, posts a deduplicated `[Auto-Completed]`
//! audit note, updates milestone rollups, and wakes items blocked on the parent.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::assert_is_empty)]

use bridge_core::{
    AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX, AUTOCLOSE_EXTERNAL_REF_PREFIX, AcceptanceCriterion,
    AgentRole, BridgeError, BridgeStore, ClaimItem, CreateItem, CreateMilestone, HubEvent,
    ItemKind, ItemStatus, MessageSource, MilestoneStatus, PostMessage, Priority,
    ReadMessagesFilter, ReleaseItem, SYSTEM_AUTHOR_ID, UpdateItem, UpsertProject, WorkItem,
};
use bridge_store::SqliteStore;

fn make_item(
    title: &str,
    kind: ItemKind,
    parent_id: Option<String>,
    pr: Option<u64>,
) -> CreateItem {
    CreateItem {
        project_slug: "bridge".to_string(),
        external_id: None,
        title: title.to_string(),
        kind,
        status: Some(ItemStatus::InProgress),
        priority: Priority::P1,
        description: String::new(),
        author_id: "neon-mac".to_string(),
        author_model: None,
        pr_number: pr,
        pr_url: None,
        branch: None,
        head_sha: None,
        checks_status: None,
        is_draft: false,
        is_fork: false,
        parent_id,
        blocked_by: Vec::new(),
        acceptance_criteria: Vec::new(),
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        from_github_sync: pr.is_some(),
        allow_checks_event: false,
    }
}

async fn mark_pr_status(store: &SqliteStore, item: &WorkItem, status: ItemStatus) {
    store
        .update_item(
            &item.id,
            UpdateItem {
                status: Some(status),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .expect("update child PR status");
}

async fn seed_bridge_project(store: &SqliteStore) {
    store
        .upsert_project(UpsertProject {
            slug: "bridge".to_string(),
            name: "Bridge".to_string(),
            repo: Some("Zane-/bridge".to_string()),
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .expect("seed project");
}

#[tokio::test]
async fn single_child_pr_merge_auto_completes_parent_releases_claim_updates_milestone_and_wakes_dependents()
 {
    let store = SqliteStore::open_in_memory().expect("open store");
    seed_bridge_project(&store).await;
    let ms = store
        .create_milestone(CreateMilestone {
            project_slug: "bridge".to_string(),
            title: "v0.7.0".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "zane".to_string(),
        })
        .await
        .expect("create milestone");

    let mut parent_input = make_item("Ship custom loader", ItemKind::Task, None, None);
    parent_input.milestone_id = Some(ms.id.clone());
    let parent = store
        .create_item(parent_input)
        .await
        .expect("create parent");

    // Claim the parent so we verify auto-completion clears the lease.
    store
        .claim_item(ClaimItem {
            item_id: parent.id.clone(),
            agent_id: "neon-mac".to_string(),
            lease_secs: Some(600),
            note: Some("working".to_string()),
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .expect("claim parent");

    // Downstream task blocked by `parent`.
    let mut dep_input = make_item("Follow-up after loader", ItemKind::Task, None, None);
    dep_input.author_id = "opus-mac".to_string();
    dep_input.blocked_by = vec![parent.id.clone()];
    let dependent = store
        .create_item(dep_input)
        .await
        .expect("create dependent");

    let child_pr = store
        .create_item(make_item(
            "feat(app): custom loader PR",
            ItemKind::Pr,
            Some(parent.id.clone()),
            Some(42),
        ))
        .await
        .expect("create child PR");

    let mut rx = store.subscribe();
    mark_pr_status(&store, &child_pr, ItemStatus::Merged).await;

    // Parent is now Merged and unclaimed.
    let updated_parent = store
        .get_item(&parent.id)
        .await
        .expect("get parent")
        .expect("parent exists");
    assert_eq!(updated_parent.status, ItemStatus::Merged);
    assert_eq!(updated_parent.assignee_id, None);
    assert_eq!(updated_parent.lease_expires_at, None);

    // Audit note recorded on item:<parent_id>.
    let parent_msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("item:{}", parent.id)),
            ..Default::default()
        })
        .await
        .expect("read parent messages");
    assert_eq!(parent_msgs.len(), 1);
    assert_eq!(parent_msgs[0].author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(parent_msgs[0].source, MessageSource::System);
    assert!(parent_msgs[0].body.contains("[Auto-Completed]"));
    assert!(parent_msgs[0].body.contains("PR #42"));

    // Downstream dependent received `[Unblocked]` wakeup automatically.
    let dep_msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("item:{}", dependent.id)),
            ..Default::default()
        })
        .await
        .expect("read dependent messages");
    assert_eq!(dep_msgs.len(), 1);
    assert!(dep_msgs[0].body.contains("[Unblocked]"));
    assert_eq!(dep_msgs[0].mentions, vec!["opus-mac".to_string()]);

    // SSE emitted both parent ItemUpdated and MilestoneUpdated with done == 1.
    let mut saw_parent_merged = false;
    let mut saw_milestone_done = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            HubEvent::ItemUpdated(it) if it.id == parent.id && it.status == ItemStatus::Merged => {
                saw_parent_merged = true;
            }
            HubEvent::MilestoneUpdated(m) if m.id == ms.id && m.counts.done == 1 => {
                saw_milestone_done = true;
            }
            _ => {}
        }
    }
    assert!(saw_parent_merged, "expected parent ItemUpdated SSE");
    assert!(saw_milestone_done, "expected MilestoneUpdated rollup SSE");
}

#[tokio::test]
async fn multi_pr_parent_waits_for_all_children_and_allows_superseded_closed_prs() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let parent = store
        .create_item(make_item("Multi-PR feature", ItemKind::Task, None, None))
        .await
        .expect("create parent");

    let pr_superseded = store
        .create_item(make_item(
            "Superseded PR #49",
            ItemKind::Pr,
            Some(parent.id.clone()),
            Some(49),
        ))
        .await
        .expect("create pr 49");
    let pr_part1 = store
        .create_item(make_item(
            "Part 1 PR #54",
            ItemKind::Pr,
            Some(parent.id.clone()),
            Some(54),
        ))
        .await
        .expect("create pr 54");
    let pr_part2 = store
        .create_item(make_item(
            "Part 2 PR #65",
            ItemKind::Pr,
            Some(parent.id.clone()),
            Some(65),
        ))
        .await
        .expect("create pr 65");

    // Closing superseded PR #49 alone must NOT close parent.
    mark_pr_status(&store, &pr_superseded, ItemStatus::Closed).await;
    assert_eq!(
        store.get_item(&parent.id).await.unwrap().unwrap().status,
        ItemStatus::InProgress
    );

    // Merging Part 1 while Part 2 is still open must NOT close parent yet.
    mark_pr_status(&store, &pr_part1, ItemStatus::Merged).await;
    assert_eq!(
        store.get_item(&parent.id).await.unwrap().unwrap().status,
        ItemStatus::InProgress
    );

    // Merging Part 2 finishes all linked children -> parent auto-completes!
    mark_pr_status(&store, &pr_part2, ItemStatus::Merged).await;
    let updated_parent = store.get_item(&parent.id).await.unwrap().unwrap();
    assert_eq!(updated_parent.status, ItemStatus::Merged);

    let msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("item:{}", parent.id)),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].body.contains("PR #54"));
    assert!(msgs[0].body.contains("PR #65"));
    assert!(!msgs[0].body.contains("PR #49"));
}

#[tokio::test]
async fn closing_only_unmerged_prs_never_auto_completes_parent() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let parent = store
        .create_item(make_item("Abandoned attempt", ItemKind::Task, None, None))
        .await
        .expect("create parent");
    let pr = store
        .create_item(make_item(
            "Rejected PR #99",
            ItemKind::Pr,
            Some(parent.id.clone()),
            Some(99),
        ))
        .await
        .expect("create pr");

    mark_pr_status(&store, &pr, ItemStatus::Closed).await;
    let reloaded = store.get_item(&parent.id).await.unwrap().unwrap();
    assert_eq!(reloaded.status, ItemStatus::InProgress);
}

#[tokio::test]
async fn detaching_last_open_followup_child_auto_completes_parent_with_merged_pr() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let parent = store
        .create_item(make_item("Files view", ItemKind::Task, None, None))
        .await
        .expect("create parent");
    let pr = store
        .create_item(make_item(
            "Files view PR #63",
            ItemKind::Pr,
            Some(parent.id.clone()),
            Some(63),
        ))
        .await
        .expect("create pr");
    let followup = store
        .create_item(make_item(
            "Low follow-up bug",
            ItemKind::Bug,
            Some(parent.id.clone()),
            None,
        ))
        .await
        .expect("create followup");

    // PR merges, but follow-up child is still open -> parent stays open.
    mark_pr_status(&store, &pr, ItemStatus::Merged).await;
    assert_eq!(
        store.get_item(&parent.id).await.unwrap().unwrap().status,
        ItemStatus::InProgress
    );

    // Detaching the follow-up into a standalone backlog item completes the parent immediately.
    store
        .update_item(
            &followup.id,
            UpdateItem {
                clear_parent: true,
                ..Default::default()
            },
        )
        .await
        .expect("detach followup");

    assert_eq!(
        store.get_item(&parent.id).await.unwrap().unwrap().status,
        ItemStatus::Merged
    );
}

#[tokio::test]
async fn release_item_and_autoclose_prefix_guard() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let parent = store
        .create_item(make_item(
            "Subtask release test",
            ItemKind::Task,
            None,
            None,
        ))
        .await
        .expect("create parent");
    let child = store
        .create_item(make_item(
            "Subtask",
            ItemKind::Task,
            Some(parent.id.clone()),
            None,
        ))
        .await
        .expect("create child");

    store
        .claim_item(ClaimItem {
            item_id: child.id.clone(),
            agent_id: "neon-mac".to_string(),
            lease_secs: Some(600),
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
            item_id: child.id.clone(),
            agent_id: "neon-mac".to_string(),
            next_status: Some(ItemStatus::Merged),
            force: false,
            actor: None,
            claim_session: None,
            stale_claim_session: None,
        })
        .await
        .expect("release child as merged");

    assert_eq!(
        store.get_item(&parent.id).await.unwrap().unwrap().status,
        ItemStatus::Merged
    );

    // Clients cannot spoof reserved `autoclose:` external_ref.
    let err = store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: format!("item:{}", parent.id),
            author_id: "neon-mac".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "spoof".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Mcp,
            external_ref: Some(format!("{AUTOCLOSE_EXTERNAL_REF_PREFIX}fake")),
        })
        .await
        .expect_err("reserved autoclose prefix must be rejected");
    assert!(matches!(err, BridgeError::InvalidInput(_)));
}

#[tokio::test]
async fn parent_with_unchecked_acceptance_criteria_stays_open_when_child_pr_merges() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut parent_input = make_item("Multi-step feature", ItemKind::Task, None, None);
    parent_input.acceptance_criteria = vec![
        AcceptanceCriterion {
            id: "ac-1".to_string(),
            text: "Backend landed".to_string(),
            done: true,
            proof: Some("PR #101".to_string()),
        },
        AcceptanceCriterion {
            id: "ac-2".to_string(),
            text: "Frontend landed".to_string(),
            done: false,
            proof: None,
        },
    ];
    let parent = store
        .create_item(parent_input)
        .await
        .expect("create parent with ACs");

    let child_pr_1 = store
        .create_item(make_item(
            "Backend PR #101",
            ItemKind::Pr,
            Some(parent.id.clone()),
            Some(101),
        ))
        .await
        .expect("create child PR 1");

    // Child PR merges, but parent still has unchecked AC -> parent must NOT auto-complete.
    mark_pr_status(&store, &child_pr_1, ItemStatus::Merged).await;
    assert_eq!(
        store.get_item(&parent.id).await.unwrap().unwrap().status,
        ItemStatus::InProgress
    );

    // Once all ACs are checked off and the final child PR merges, parent auto-completes cleanly.
    store
        .update_item(
            &parent.id,
            UpdateItem {
                acceptance_criteria: Some(vec![
                    AcceptanceCriterion {
                        id: "ac-1".to_string(),
                        text: "Backend landed".to_string(),
                        done: true,
                        proof: Some("PR #101".to_string()),
                    },
                    AcceptanceCriterion {
                        id: "ac-2".to_string(),
                        text: "Frontend landed".to_string(),
                        done: true,
                        proof: Some("PR #102".to_string()),
                    },
                ]),
                ..Default::default()
            },
        )
        .await
        .expect("check off remaining AC");

    let child_pr_2 = store
        .create_item(make_item(
            "Frontend PR #102",
            ItemKind::Pr,
            Some(parent.id.clone()),
            Some(102),
        ))
        .await
        .expect("create child PR 2");
    mark_pr_status(&store, &child_pr_2, ItemStatus::Merged).await;
    assert_eq!(
        store.get_item(&parent.id).await.unwrap().unwrap().status,
        ItemStatus::Merged
    );
}

#[tokio::test]
async fn ac_open_on_merge_external_ref_is_reserved_for_hub_system_messages() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let item = store
        .create_item(make_item("Task with ACs", ItemKind::Task, None, None))
        .await
        .unwrap();
    let ext_ref = format!("{AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX}{}:pr:101", item.id);

    let squat = store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: format!("item:{}", item.id),
            author_id: "neon-mac".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "spoof".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Mcp,
            external_ref: Some(ext_ref.clone()),
        })
        .await;
    assert!(matches!(squat, Err(BridgeError::InvalidInput(_))));

    store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: format!("item:{}", item.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Open ACs Remaining] kept open".to_string(),
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: Some(ext_ref),
        })
        .await
        .expect("hub system ac-open-on-merge note allowed");
}
