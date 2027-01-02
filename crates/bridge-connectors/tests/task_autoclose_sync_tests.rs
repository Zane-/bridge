//! Integration tests for GitHub sync task reconciliation, non-PR `pr_number` closure, and parent
//! auto-completion sweeps.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use bridge_connectors::{CommandOutput, GitHubBridge};
use bridge_core::{
    AcceptanceCriterion, BridgeStore, ClaimItem, CreateItem, ItemKind, ItemStatus, MessageSource,
    Priority, ReadMessagesFilter, SYSTEM_AUTHOR_ID, UpdateItem,
};
use common::InMemoryStore;
use common::fake_runner::FakeCommandRunner;

fn ok_out(stdout: String) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout,
        stderr: String::new(),
    }
}

fn task_item(
    title: &str,
    status: ItemStatus,
    pr_number: Option<u64>,
    parent_id: Option<String>,
) -> CreateItem {
    CreateItem {
        project_slug: "bridge".to_string(),
        external_id: None,
        title: title.to_string(),
        kind: if pr_number.is_some() && parent_id.is_some() {
            ItemKind::Pr
        } else {
            ItemKind::Task
        },
        status: Some(status),
        priority: Priority::P1,
        description: String::new(),
        author_id: "neon-mac".to_string(),
        author_model: Some("Antigravity".to_string()),
        pr_number,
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
        from_github_sync: true,
        allow_checks_event: false,
    }
}

async fn assert_status(store: &InMemoryStore, id: &str, expected: ItemStatus) {
    assert_eq!(store.get_item(id).await.unwrap().unwrap().status, expected);
}

#[tokio::test]
async fn reconcile_closed_prs_transitions_non_pr_tasks_with_pr_number() {
    let store = InMemoryStore::new();
    let direct_task = store
        .create_item(task_item(
            "Project Skills UI",
            ItemStatus::InReview,
            Some(65),
            None,
        ))
        .await
        .unwrap();

    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out("[]".to_string())),
        Ok(ok_out(
            serde_json::json!([{
                "number": 65,
                "mergedAt": "2026-12-27T12:05:00Z",
                "headRefOid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            }])
            .to_string(),
        )),
    ]);

    let gh = GitHubBridge::new(store.clone(), runner);
    let report = gh
        .sync_open_prs("bridge", "Zane-/bridge", None)
        .await
        .unwrap();

    assert_eq!(report.merged, 1);
    assert_status(&store, &direct_task.id, ItemStatus::Merged).await;
}

#[tokio::test]
async fn sync_auto_completes_merged_parent_and_keeps_abandoned_parent_open() {
    let store = InMemoryStore::new();
    let parent = store
        .create_item(task_item("Files View", ItemStatus::InProgress, None, None))
        .await
        .unwrap();
    let _child_62 = store
        .create_item(task_item(
            "Files API #62",
            ItemStatus::Merged,
            Some(62),
            Some(parent.id.clone()),
        ))
        .await
        .unwrap();
    let child_63 = store
        .create_item(task_item(
            "Files UI #63",
            ItemStatus::InReview,
            Some(63),
            Some(parent.id.clone()),
        ))
        .await
        .unwrap();

    let abandoned = store
        .create_item(task_item("Abandoned", ItemStatus::InProgress, None, None))
        .await
        .unwrap();
    let abandoned_pr = store
        .create_item(task_item(
            "Rejected #61",
            ItemStatus::InReview,
            Some(61),
            Some(abandoned.id.clone()),
        ))
        .await
        .unwrap();

    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out("[]".to_string())),
        Ok(ok_out(
            serde_json::json!([{
                "number": 63,
                "mergedAt": "2026-12-27T12:00:00Z",
                "headRefOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }])
            .to_string(),
        )),
        Ok(ok_out(
            serde_json::json!({
                "number": 61,
                "state": "CLOSED",
                "mergedAt": null,
                "headRefOid": "cccccccccccccccccccccccccccccccccccccccc"
            })
            .to_string(),
        )),
    ]);

    let gh = GitHubBridge::new(store.clone(), runner);
    let report = gh
        .sync_open_prs("bridge", "Zane-/bridge", None)
        .await
        .unwrap();

    assert_eq!(
        (report.merged, report.closed, report.auto_completed_tasks),
        (1, 1, 1)
    );
    assert_status(&store, &child_63.id, ItemStatus::Merged).await;
    assert_status(&store, &parent.id, ItemStatus::Merged).await;
    assert_status(&store, &abandoned_pr.id, ItemStatus::Closed).await;
    assert_status(&store, &abandoned.id, ItemStatus::InProgress).await;
}

/// Task sync decides when a mirrored task is done. If its PR finished it too, the two syncs would
/// reopen and close it in turns.
#[tokio::test]
async fn a_pr_takes_a_mirrored_task_through_review_but_never_finishes_it() {
    let store = InMemoryStore::new();
    let mut input = task_item("P4.3 — From the file", ItemStatus::Ready, Some(70), None);
    input.external_readonly = true;
    input.description = "Task file".to_string();
    let task = store.create_item(input).await.unwrap();

    let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let open = serde_json::json!([{
        "number": 70, "title": "A PR title", "url": "https://github.com/Zane-/bridge/pull/70",
        "headRefName": "bridge/opus-mac/p4-3", "headRefOid": sha, "isDraft": false,
        "body": "A PR body", "statusCheckRollup": []
    }]);
    let merged = serde_json::json!([{
        "number": 70, "mergedAt": "2026-12-28T12:00:00Z", "headRefOid": sha
    }]);
    // The third sync has nothing left to look up, so it only lists the open PRs.
    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(open.to_string())),
        Ok(ok_out("[]".to_string())),
        Ok(ok_out(merged.to_string())),
        Ok(ok_out("[]".to_string())),
    ]);
    let gh = GitHubBridge::new(store.clone(), runner);

    for expected in [
        ItemStatus::InReview,
        ItemStatus::InProgress,
        ItemStatus::InProgress,
    ] {
        gh.sync_open_prs("bridge", "Zane-/bridge", None)
            .await
            .unwrap();
        assert_status(&store, &task.id, expected).await;
    }
    let after = store.get_item(&task.id).await.unwrap().unwrap();
    assert_eq!(after.title, "P4.3 — From the file");
    assert_eq!(after.description, "Task file");
    assert_eq!(after.head_sha.as_deref(), Some(sha));
}

#[tokio::test]
async fn importing_github_reviews_leaves_a_mirrored_task_where_its_pr_put_it() {
    let store = InMemoryStore::new();
    let mut input = task_item("P4.3 — From the file", ItemStatus::Ready, Some(70), None);
    input.external_readonly = true;
    let task = store.create_item(input).await.unwrap();

    let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let review = |verdict: &str, head: &str| {
        serde_json::json!([{
            "author": { "login": "reviewer" },
            "authorAssociation": "OWNER",
            "body": format!("CROSS-REVIEW: {verdict} (reviewer: codex, head: {head})\n\nNotes."),
            "createdAt": "2026-12-28T11:00:00Z"
        }])
    };
    // A verdict on an older head, while the pull request is open.
    let open = serde_json::json!([{
        "number": 70, "headRefName": "bridge/opus-mac/p4-3", "headRefOid": sha, "isDraft": false,
        "comments": review("CHANGES REQUESTED", "bbbbbbb")
    }]);
    // A verdict on the merged head, seen by the sync that follows the merge.
    let merged = serde_json::json!({
        "number": 70, "headRefName": "bridge/opus-mac/p4-3", "headRefOid": sha, "isDraft": false,
        "state": "MERGED", "mergedAt": "2026-12-28T12:00:00Z",
        "comments": review("APPROVED", sha)
    });
    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(open.to_string())),
        Ok(ok_out(merged.to_string())),
    ]);
    let gh = GitHubBridge::new(store.clone(), runner);

    let report = gh
        .sync_open_prs("bridge", "Zane-/bridge", None)
        .await
        .unwrap();
    assert_eq!(report.reviews_imported, 1);
    assert_status(&store, &task.id, ItemStatus::InReview).await;

    let report = gh
        .sync_open_prs("bridge", "Zane-/bridge", Some(&[70]))
        .await
        .unwrap();
    assert_eq!(report.reviews_imported, 1);
    assert_status(&store, &task.id, ItemStatus::InProgress).await;
}

fn ac(id: &str, text: &str, done: bool) -> AcceptanceCriterion {
    AcceptanceCriterion {
        id: id.to_string(),
        text: text.to_string(),
        done,
        proof: None,
    }
}

async fn item_notes(store: &InMemoryStore, item_id: &str) -> Vec<bridge_core::Message> {
    store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("item:{item_id}")),
            ..Default::default()
        })
        .await
        .unwrap()
}

fn merged_pr_json(number: u64, body: &str) -> String {
    serde_json::json!({
        "number": number,
        "title": "Partial delivery PR",
        "url": format!("https://github.com/org/bridge/pull/{number}"),
        "headRefName": "bridge/neon-mac/partial",
        "headRefOid": "dddddddddddddddddddddddddddddddddddddddd",
        "isDraft": false,
        "body": body,
        "state": "MERGED",
        "mergedAt": "2026-12-30T12:00:00Z",
        "statusCheckRollup": []
    })
    .to_string()
}

async fn make_ac_task(
    store: &InMemoryStore,
    title: &str,
    status: ItemStatus,
    blocked_by: Vec<String>,
    acs: Vec<AcceptanceCriterion>,
) -> bridge_core::WorkItem {
    let mut input = task_item(title, status, None, None);
    input.blocked_by = blocked_by;
    input.acceptance_criteria = acs;
    store.create_item(input).await.unwrap()
}

async fn claim_by_neon(store: &InMemoryStore, item_id: &str) {
    store
        .claim_item(ClaimItem {
            item_id: item_id.to_string(),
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
}

#[tokio::test]
async fn close_referenced_tasks_on_merge_keeps_unchecked_acs_open_and_dedupes_defanged_note() {
    let store = InMemoryStore::new();
    let open_ac = |text: &str| vec![ac("ac-1", text, false)];
    let closed_blocker = make_ac_task(&store, "Done", ItemStatus::Merged, vec![], vec![]).await;
    let open_blocker = make_ac_task(&store, "Open", ItemStatus::InProgress, vec![], vec![]).await;

    let claimed_task = make_ac_task(
        &store,
        "Claimed task",
        ItemStatus::InReview,
        vec![],
        vec![
            ac("ac-1", "Core logic merged", true),
            ac(
                "ac-2",
                "Verify with @opus-mac and @all before closing",
                false,
            ),
        ],
    )
    .await;
    claim_by_neon(&store, &claimed_task.id).await;
    let blocked_clear = make_ac_task(
        &store,
        "Blocked clear",
        ItemStatus::Blocked,
        vec![closed_blocker.id],
        open_ac("Finish follow-up docs"),
    )
    .await;
    let blocked_open = make_ac_task(
        &store,
        "Blocked open",
        ItemStatus::Blocked,
        vec![open_blocker.id],
        open_ac("Still blocked AC"),
    )
    .await;
    let all_done = make_ac_task(
        &store,
        "All done",
        ItemStatus::InProgress,
        vec![],
        vec![ac("ac-1", "Verified", true)],
    )
    .await;
    let empty_ac = make_ac_task(&store, "No ACs", ItemStatus::InProgress, vec![], vec![]).await;

    let targets = [
        (&claimed_task.id, ItemStatus::InProgress),
        (&blocked_clear.id, ItemStatus::Ready),
        (&blocked_open.id, ItemStatus::Blocked),
        (&all_done.id, ItemStatus::Merged),
        (&empty_ac.id, ItemStatus::Merged),
    ];
    let refs: Vec<&str> = targets.iter().map(|(id, _)| &id[..8]).collect();
    let pr_json = merged_pr_json(88, &format!("Closes {}", refs.join(", ")));
    let gh = GitHubBridge::new(
        store.clone(),
        FakeCommandRunner::new(vec![Ok(ok_out(pr_json.clone())), Ok(ok_out(pr_json))]),
    );

    let report = gh
        .sync_open_prs("bridge", "org/bridge", Some(&[88]))
        .await
        .unwrap();
    assert_eq!(report.auto_completed_tasks, 2);
    for (id, expected) in targets {
        assert_status(&store, id, expected).await;
    }

    let msgs = item_notes(&store, &claimed_task.id).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        (msgs[0].author_id.as_str(), msgs[0].source),
        (SYSTEM_AUTHOR_ID, MessageSource::System)
    );
    assert_eq!(
        msgs[0].external_ref.as_deref(),
        Some(format!("ac-open-on-merge:{}:pr:88", claimed_task.id).as_str())
    );
    assert_eq!(msgs[0].mentions, Vec::<String>::new());
    assert!(
        msgs[0].body.contains("[Open ACs Remaining]")
            && !msgs[0].body.contains("Core logic merged")
    );
    assert!(msgs[0].body.contains("@\u{200B}opus-mac") && msgs[0].body.contains("@\u{200B}all"));

    gh.sync_open_prs("bridge", "org/bridge", Some(&[88]))
        .await
        .unwrap();
    assert_eq!(item_notes(&store, &claimed_task.id).await.len(), 1);
}

#[tokio::test]
async fn close_referenced_tasks_on_merge_keeps_claimed_blocked_and_resets_unclaimed_reviewing() {
    let store = InMemoryStore::new();
    let open_ac = |text: &str| vec![ac("ac-1", text, false)];
    let open_blocker = make_ac_task(&store, "Open", ItemStatus::InProgress, vec![], vec![]).await;

    let claimed_blocked = make_ac_task(
        &store,
        "Claimed blocked open",
        ItemStatus::Blocked,
        vec![open_blocker.id],
        open_ac("Still blocked while claimed"),
    )
    .await;
    claim_by_neon(&store, &claimed_blocked.id).await;

    let unclaimed_in_review = make_ac_task(
        &store,
        "Unclaimed reviewing",
        ItemStatus::InReview,
        vec![],
        open_ac("Pending QA"),
    )
    .await;
    let unclaimed_approved = make_ac_task(
        &store,
        "Unclaimed approved",
        ItemStatus::Approved,
        vec![],
        open_ac("Pending deploy"),
    )
    .await;
    let unclaimed_changes_req = make_ac_task(
        &store,
        "Unclaimed changes requested",
        ItemStatus::ChangesRequested,
        vec![],
        open_ac("Follow-up polish"),
    )
    .await;

    let targets = [
        (&claimed_blocked.id, ItemStatus::Blocked),
        (&unclaimed_in_review.id, ItemStatus::Ready),
        (&unclaimed_approved.id, ItemStatus::Ready),
        (&unclaimed_changes_req.id, ItemStatus::Ready),
    ];
    let refs: Vec<&str> = targets.iter().map(|(id, _)| &id[..8]).collect();
    let pr_json = merged_pr_json(89, &format!("Closes {}", refs.join(", ")));
    let gh = GitHubBridge::new(
        store.clone(),
        FakeCommandRunner::new(vec![Ok(ok_out(pr_json))]),
    );

    let report = gh
        .sync_open_prs("bridge", "org/bridge", Some(&[89]))
        .await
        .unwrap();
    assert_eq!(report.auto_completed_tasks, 0);
    for (id, expected) in targets {
        assert_status(&store, id, expected).await;
        assert_eq!(item_notes(&store, id).await.len(), 1);
    }
}

#[tokio::test]
async fn reconcile_parent_completions_keeps_parent_with_unchecked_acs_open_and_closes_when_done() {
    let store = InMemoryStore::new();
    let mut parent_input = task_item("Parent with open ACs", ItemStatus::InProgress, None, None);
    parent_input.acceptance_criteria = vec![ac("ac-1", "Confirm rollout with @neon-mac", false)];
    let parent = store.create_item(parent_input).await.unwrap();
    let _child = store
        .create_item(task_item(
            "Merged child PR #91",
            ItemStatus::Merged,
            Some(91),
            Some(parent.id.clone()),
        ))
        .await
        .unwrap();

    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out("[]".to_string())),
        Ok(ok_out("[]".to_string())),
        Ok(ok_out("[]".to_string())),
    ]);
    let gh = GitHubBridge::new(store.clone(), runner);

    // First sync: parent has unchecked AC -> stays open and gets one `[Open ACs Remaining]` note.
    let report1 = gh
        .sync_open_prs("bridge", "org/bridge", None)
        .await
        .unwrap();
    assert_eq!(report1.auto_completed_tasks, 0);
    assert_status(&store, &parent.id, ItemStatus::InProgress).await;

    let msgs1 = item_notes(&store, &parent.id).await;
    assert_eq!(msgs1.len(), 1);
    assert_eq!(msgs1[0].author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(msgs1[0].source, MessageSource::System);
    assert_eq!(
        msgs1[0].external_ref.as_deref(),
        Some(format!("ac-open-on-merge:{}:children", parent.id).as_str())
    );
    assert_eq!(msgs1[0].mentions, Vec::<String>::new());
    assert!(msgs1[0].body.contains("[Open ACs Remaining]"));
    assert!(msgs1[0].body.contains("@\u{200B}neon-mac"));

    // Second sync: still open and still only ONE note (deduped).
    let report2 = gh
        .sync_open_prs("bridge", "org/bridge", None)
        .await
        .unwrap();
    assert_eq!(report2.auto_completed_tasks, 0);
    assert_status(&store, &parent.id, ItemStatus::InProgress).await;
    assert_eq!(item_notes(&store, &parent.id).await.len(), 1);

    // Check off the AC -> third sync auto-completes the parent cleanly!
    store
        .update_item(
            &parent.id,
            UpdateItem {
                acceptance_criteria: Some(vec![ac("ac-1", "Confirm rollout with @neon-mac", true)]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let report3 = gh
        .sync_open_prs("bridge", "org/bridge", None)
        .await
        .unwrap();
    assert_eq!(report3.auto_completed_tasks, 1);
    assert_status(&store, &parent.id, ItemStatus::Merged).await;
}

#[tokio::test]
async fn direct_pr_task_with_unchecked_acs_stays_open_on_upsert_pr_merge_and_dedupes_note() {
    let store = InMemoryStore::new();
    let open_blocker =
        make_ac_task(&store, "Blocker", ItemStatus::InProgress, vec![], vec![]).await;

    let mut claimed_input = task_item("Direct claimed task", ItemStatus::InReview, Some(101), None);
    claimed_input.acceptance_criteria = vec![
        ac("ac-1", "Code merged", true),
        ac("ac-2", "Verify telemetry with @opus-mac", false),
    ];
    let claimed_task = store.create_item(claimed_input).await.unwrap();
    store
        .claim_item(ClaimItem {
            item_id: claimed_task.id.clone(),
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

    let mut unclaimed_input = task_item(
        "Direct unclaimed task",
        ItemStatus::InReview,
        Some(102),
        None,
    );
    unclaimed_input.acceptance_criteria = vec![ac("ac-1", "Run manual QA", false)];
    let unclaimed_task = store.create_item(unclaimed_input).await.unwrap();

    let mut blocked_input = task_item("Direct blocked task", ItemStatus::InReview, Some(103), None);
    blocked_input.blocked_by = vec![open_blocker.id];
    blocked_input.acceptance_criteria = vec![ac("ac-1", "Wait for blocker", false)];
    let blocked_task = store.create_item(blocked_input).await.unwrap();
    store
        .claim_item(ClaimItem {
            item_id: blocked_task.id.clone(),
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

    let pr101 = merged_pr_json(101, "Direct PR for claimed task");
    let pr102 = merged_pr_json(102, "Direct PR for unclaimed task");
    let pr103 = merged_pr_json(103, "Direct PR for blocked task");
    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(pr101.clone())),
        Ok(ok_out(pr102)),
        Ok(ok_out(pr103)),
        Ok(ok_out(pr101)),
    ]);
    let gh = GitHubBridge::new(store.clone(), runner);

    let report = gh
        .sync_open_prs("bridge", "org/bridge", Some(&[101, 102, 103]))
        .await
        .unwrap();
    assert_eq!(report.merged, 0);
    assert_status(&store, &claimed_task.id, ItemStatus::InProgress).await;
    assert_status(&store, &unclaimed_task.id, ItemStatus::Ready).await;
    assert_status(&store, &blocked_task.id, ItemStatus::Blocked).await;

    let notes = item_notes(&store, &claimed_task.id).await;
    assert_eq!(notes.len(), 1);
    assert_eq!(
        notes[0].external_ref.as_deref(),
        Some(format!("ac-open-on-merge:{}:pr:101", claimed_task.id).as_str())
    );
    assert!(notes[0].body.contains("[Open ACs Remaining]"));
    assert!(notes[0].body.contains("@\u{200B}opus-mac"));
    assert_eq!(item_notes(&store, &unclaimed_task.id).await.len(), 1);
    assert_eq!(item_notes(&store, &blocked_task.id).await.len(), 1);

    // Re-syncing PR #101 must keep it InProgress and NOT duplicate the note.
    gh.sync_open_prs("bridge", "org/bridge", Some(&[101]))
        .await
        .unwrap();
    assert_status(&store, &claimed_task.id, ItemStatus::InProgress).await;
    assert_eq!(item_notes(&store, &claimed_task.id).await.len(), 1);
}

#[tokio::test]
async fn reconcile_closed_prs_keeps_direct_pr_task_with_unchecked_acs_open_without_looping() {
    let store = InMemoryStore::new();
    let mut claimed_input = task_item(
        "Direct reconcile task",
        ItemStatus::InReview,
        Some(111),
        None,
    );
    claimed_input.acceptance_criteria = vec![ac("ac-1", "Confirm migration", false)];
    let claimed_task = store.create_item(claimed_input).await.unwrap();
    store
        .claim_item(ClaimItem {
            item_id: claimed_task.id.clone(),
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

    let mut unclaimed_input = task_item(
        "Direct reconcile unclaimed",
        ItemStatus::Approved,
        Some(112),
        None,
    );
    unclaimed_input.acceptance_criteria = vec![ac("ac-1", "Update changelog", false)];
    let unclaimed_task = store.create_item(unclaimed_input).await.unwrap();

    let merged_list = serde_json::json!([
        {
            "number": 111,
            "mergedAt": "2026-12-30T12:00:00Z",
            "headRefOid": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
        },
        {
            "number": 112,
            "mergedAt": "2026-12-30T12:05:00Z",
            "headRefOid": "ffffffffffffffffffffffffffffffffffffffff"
        }
    ])
    .to_string();

    // Sync 1: open list `[]` + merged list (reconciles 111 & 112 -> InProgress & Ready + notes).
    // Sync 2: open list `[]` ONLY — both already reconciled, so NO merged-list gh call!
    // Sync 3 (after checking off 111's AC): open list `[]` + merged list -> transitions 111 to Merged!
    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out("[]".to_string())),
        Ok(ok_out(merged_list.clone())),
        Ok(ok_out("[]".to_string())),
        Ok(ok_out("[]".to_string())),
        Ok(ok_out(merged_list)),
    ]);
    let gh = GitHubBridge::new(store.clone(), runner.clone());

    let report1 = gh
        .sync_open_prs("bridge", "org/bridge", None)
        .await
        .unwrap();
    assert_eq!(report1.merged, 0);
    assert_eq!(report1.updated, 2);
    assert_status(&store, &claimed_task.id, ItemStatus::InProgress).await;
    assert_status(&store, &unclaimed_task.id, ItemStatus::Ready).await;
    assert_eq!(item_notes(&store, &claimed_task.id).await.len(), 1);
    assert_eq!(item_notes(&store, &unclaimed_task.id).await.len(), 1);

    let calls_after_sync1 = runner.calls().len();
    assert_eq!(calls_after_sync1, 2);

    // Second sync must skip both reconciled tasks without issuing any extra merged-PR gh lookup.
    let report2 = gh
        .sync_open_prs("bridge", "org/bridge", None)
        .await
        .unwrap();
    assert_eq!((report2.merged, report2.updated), (0, 0));
    assert_eq!(runner.calls().len(), calls_after_sync1 + 1);
    assert_eq!(item_notes(&store, &claimed_task.id).await.len(), 1);
    assert_eq!(item_notes(&store, &unclaimed_task.id).await.len(), 1);

    // Once ACs on task #111 are checked off, the next sync reconciles it to Merged.
    store
        .update_item(
            &claimed_task.id,
            UpdateItem {
                acceptance_criteria: Some(vec![ac("ac-1", "Confirm migration", true)]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let report3 = gh
        .sync_open_prs("bridge", "org/bridge", None)
        .await
        .unwrap();
    assert_eq!(report3.merged, 1);
    assert_status(&store, &claimed_task.id, ItemStatus::Merged).await;
    assert_status(&store, &unclaimed_task.id, ItemStatus::Ready).await;
    let unclaimed_after = store.get_item(&unclaimed_task.id).await.unwrap().unwrap();
    assert_eq!(unclaimed_after.pr_state, Some(bridge_core::PrState::Merged));
}

#[tokio::test]
async fn reconcile_backfills_pr_state_on_legacy_ac_open_on_merge_and_mirrored_tasks() {
    let store = InMemoryStore::new();
    let mut legacy_ac_input = task_item(
        "Legacy open-for-AC task",
        ItemStatus::Ready,
        Some(267),
        None,
    );
    legacy_ac_input.acceptance_criteria = vec![ac("ac-1", "Verify on iPhone", false)];
    legacy_ac_input.is_draft = true;
    let legacy_ac_task = store.create_item(legacy_ac_input).await.unwrap();
    // Simulate a pre-existing `[Open ACs Remaining]` note from before `pr_state` existed.
    store
        .post_message(bridge_core::PostMessage {
            project_slug: "bridge".to_string(),
            channel: format!("item:{}", legacy_ac_task.id),
            author_id: bridge_core::SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(bridge_core::AgentRole::Agent),
            body: "[Open ACs Remaining] PR #267 merged".to_string(),
            mentions: Vec::new(),
            source: bridge_core::MessageSource::System,
            external_ref: Some(bridge_core::ac_open_on_merge_pr_external_ref(
                &legacy_ac_task.id,
                267,
            )),
        })
        .await
        .unwrap();

    let mut mirrored_input = task_item("Mirrored task", ItemStatus::InProgress, Some(268), None);
    mirrored_input.external_readonly = true;
    let mirrored_task = store.create_item(mirrored_input).await.unwrap();

    let merged_list = serde_json::json!([
        {
            "number": 267,
            "mergedAt": "2026-12-31T05:49:31Z",
            "headRefOid": "1354659e00000000000000000000000000000000"
        },
        {
            "number": 268,
            "mergedAt": "2026-12-31T05:50:00Z",
            "headRefOid": "2354659e00000000000000000000000000000000"
        }
    ])
    .to_string();

    // Sync 1: open list `[]` + merged list reconciles pr_state = Merged on both tasks.
    // Sync 2: open list `[]` ONLY — both now have terminal pr_state, so zero extra gh lookups!
    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out("[]".to_string())),
        Ok(ok_out(merged_list)),
        Ok(ok_out("[]".to_string())),
    ]);
    let gh = GitHubBridge::new(store.clone(), runner.clone());

    gh.sync_open_prs("bridge", "org/bridge", None)
        .await
        .unwrap();
    let ac_after = store.get_item(&legacy_ac_task.id).await.unwrap().unwrap();
    assert_eq!(ac_after.status, ItemStatus::Ready);
    assert_eq!(ac_after.pr_state, Some(bridge_core::PrState::Merged));
    assert!(!ac_after.is_draft);

    let mirrored_after = store.get_item(&mirrored_task.id).await.unwrap().unwrap();
    assert_eq!(mirrored_after.status, ItemStatus::InProgress);
    assert_eq!(mirrored_after.pr_state, Some(bridge_core::PrState::Merged));

    let calls_after_sync1 = runner.calls().len();
    assert_eq!(calls_after_sync1, 2);

    gh.sync_open_prs("bridge", "org/bridge", None)
        .await
        .unwrap();
    assert_eq!(runner.calls().len(), calls_after_sync1 + 1);
}
