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
