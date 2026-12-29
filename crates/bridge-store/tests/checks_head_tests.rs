//! A checks verdict belongs to one commit: moving a PR item's head must not carry it over.

#![allow(clippy::unwrap_used)]

use bridge_core::{BridgeStore, CreateItem, ItemKind, Priority, UpdateItem, UpsertProject};
use bridge_store::SqliteStore;

async fn store_with_item(checks: Option<&str>) -> (SqliteStore, String) {
    let store = SqliteStore::open_in_memory().unwrap();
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
    let item = store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "PR".to_string(),
            kind: ItemKind::Pr,
            status: None,
            priority: Priority::P1,
            description: String::new(),
            author_id: "opus-mac".to_string(),
            author_model: None,
            pr_number: Some(1),
            pr_url: None,
            branch: None,
            head_sha: Some("aaaa1111".to_string()),
            checks_status: checks.map(str::to_string),
            is_draft: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: true,
        })
        .await
        .unwrap();
    (store, item.id)
}

async fn move_head(
    store: &SqliteStore,
    id: &str,
    head: &str,
    checks: Option<&str>,
) -> Option<String> {
    store
        .update_item(
            id,
            UpdateItem {
                head_sha: Some(head.to_string()),
                checks_status: checks.map(str::to_string),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .checks_status
}

#[tokio::test]
async fn new_head_without_a_verdict_is_pending() {
    let (store, id) = store_with_item(Some("green")).await;
    assert_eq!(
        move_head(&store, &id, "bbbb2222", None).await.as_deref(),
        Some("pending")
    );
}

#[tokio::test]
async fn new_head_keeps_the_verdict_it_arrives_with() {
    let (store, id) = store_with_item(Some("green")).await;
    assert_eq!(
        move_head(&store, &id, "bbbb2222", Some("green"))
            .await
            .as_deref(),
        Some("green")
    );
}

#[tokio::test]
async fn same_head_keeps_the_verdict() {
    let (store, id) = store_with_item(Some("green")).await;
    assert_eq!(
        move_head(&store, &id, "aaaa1111", None).await.as_deref(),
        Some("green")
    );
}

#[tokio::test]
async fn a_pr_that_never_had_checks_stays_without_a_verdict() {
    let (store, id) = store_with_item(None).await;
    assert_eq!(move_head(&store, &id, "bbbb2222", None).await, None);
}
