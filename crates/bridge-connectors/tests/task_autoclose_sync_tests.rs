//! Integration tests for GitHub sync task reconciliation, non-PR `pr_number` closure, and parent
//! auto-completion sweeps.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use bridge_connectors::{CommandOutput, GitHubBridge};
use bridge_core::{BridgeStore, CreateItem, ItemKind, ItemStatus, Priority};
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
        parent_id,
        blocked_by: Vec::new(),
        acceptance_criteria: Vec::new(),
        external_readonly: false,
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
