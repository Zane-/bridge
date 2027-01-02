//! GitHub sync into the real store: a PR that starts to conflict wakes its author once.

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bridge_connectors::{CommandOutput, CommandRunner, GitHubBridge};
use bridge_core::{
    BridgeResult, BridgeStore, ClaimItem, CreateItem, ItemKind, ItemStatus, Message, MessageSource,
    Priority, ReadMessagesFilter, SYSTEM_AUTHOR_ID, UpdateItem, WorkItem,
};
use bridge_dispatch::is_bridge_system_work_wakeup;
use bridge_store::SqliteStore;

/// Lists the PRs it was last given.
#[derive(Default)]
struct FakeGh(Mutex<String>);

#[async_trait]
impl CommandRunner for FakeGh {
    async fn run(
        &self,
        _program: &str,
        _args: &[String],
        _stdin: Option<&str>,
    ) -> BridgeResult<CommandOutput> {
        Ok(CommandOutput {
            status_code: 0,
            stdout: self.0.lock().unwrap().clone(),
            stderr: String::new(),
        })
    }
}

struct Hub {
    store: Arc<SqliteStore>,
    gh: Arc<FakeGh>,
    bridge: GitHubBridge,
}

impl Hub {
    fn new() -> Self {
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let gh = Arc::new(FakeGh::default());
        Self {
            store: store.clone(),
            gh: gh.clone(),
            bridge: GitHubBridge::new(store, gh),
        }
    }

    async fn sync(&self, head: &str, mergeable: &str, fork: bool) -> WorkItem {
        *self.gh.0.lock().unwrap() = serde_json::json!([{
            "number": 7, "title": "Ping @neon-mac", "url": "https://github.com/o/r/pull/7",
            "headRefName": "bridge/opus-mac/x", "headRefOid": head, "isDraft": false,
            "body": "B", "statusCheckRollup": [], "comments": [], "reviews": [],
            "mergeable": mergeable, "isCrossRepository": fork,
        }])
        .to_string();
        self.bridge
            .sync_open_prs("bridge", "o/r", None)
            .await
            .unwrap();
        self.store
            .find_item_by_pr("bridge", 7)
            .await
            .unwrap()
            .unwrap()
    }

    async fn wakes(&self, item: &WorkItem) -> Vec<Message> {
        self.store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("bridge".to_string()),
                channel: Some(format!("item:{}", item.id)),
                ..Default::default()
            })
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn the_author_is_woken_once_per_conflict() {
    let hub = Hub::new();
    let item = hub.sync("aaaa1111", "MERGEABLE", false).await;
    assert!(hub.wakes(&item).await.is_empty());

    // Still conflicting at the next sync, and after a push that didn't resolve it.
    for (head, mergeable) in [
        ("aaaa1111", "CONFLICTING"),
        ("aaaa1111", "CONFLICTING"),
        ("bbbb2222", "UNKNOWN"),
        ("bbbb2222", "CONFLICTING"),
    ] {
        let item = hub.sync(head, mergeable, false).await;
        assert_eq!(item.has_conflicts, Some(true));
        assert_eq!(hub.wakes(&item).await.len(), 1);
    }
    let wake = hub.wakes(&item).await.remove(0);
    assert_eq!(wake.source, MessageSource::System);
    assert_eq!(wake.author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(wake.mentions, ["opus-mac"], "the title pings nobody");
    assert!(wake.body.contains("[Conflicts] PR #7"), "{}", wake.body);
    assert!(
        is_bridge_system_work_wakeup(&wake),
        "the turn may push a fix"
    );

    // Resolved, then a new conflict.
    hub.sync("cccc3333", "MERGEABLE", false).await;
    hub.sync("cccc3333", "CONFLICTING", false).await;
    assert_eq!(hub.wakes(&item).await.len(), 2);
}

#[tokio::test]
async fn a_pr_first_seen_with_conflicts_wakes_its_author() {
    let hub = Hub::new();
    let item = hub.sync("aaaa1111", "CONFLICTING", false).await;
    assert_eq!(item.has_conflicts, Some(true));
    assert_eq!(hub.wakes(&item).await.len(), 1);
}

#[tokio::test]
async fn a_fork_cannot_wake_the_agent_its_branch_names() {
    let hub = Hub::new();
    let item = hub.sync("aaaa1111", "CONFLICTING", true).await;
    assert_eq!(item.has_conflicts, Some(true));
    assert_eq!(item.author_id, "opus-mac");
    assert!(hub.wakes(&item).await.is_empty());
}

#[tokio::test]
async fn a_closed_item_wakes_nobody_and_another_pr_starts_clean() {
    let hub = Hub::new();
    let item = hub.sync("aaaa1111", "MERGEABLE", false).await;
    let update = |patch| hub.store.update_item(&item.id, patch);
    update(UpdateItem {
        status: Some(ItemStatus::Closed),
        ..Default::default()
    })
    .await
    .unwrap();
    let item = hub.sync("aaaa1111", "CONFLICTING", false).await;
    assert_eq!(item.has_conflicts, Some(true));
    assert!(hub.wakes(&item).await.is_empty());

    let moved = update(UpdateItem {
        pr_number: Some(8),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(moved.has_conflicts, None);
}

#[tokio::test]
async fn a_mirrored_tasks_pr_wakes_the_agent_that_opened_it_not_the_claim_holder() {
    for (author, expected) in [("opus-mac", "opus-mac"), (SYSTEM_AUTHOR_ID, "neon-mac")] {
        let hub = Hub::new();
        let task = hub
            .store
            .create_item(CreateItem {
                project_slug: "bridge".to_string(),
                external_id: Some("T1".to_string()),
                title: "Mirrored".to_string(),
                kind: ItemKind::Task,
                status: Some(ItemStatus::InReview),
                priority: Priority::P1,
                description: String::new(),
                author_id: author.to_string(),
                author_model: None,
                pr_number: Some(7),
                pr_url: None,
                branch: None,
                head_sha: None,
                checks_status: None,
                is_draft: false,
                is_fork: false,
                parent_id: None,
                blocked_by: Vec::new(),
                acceptance_criteria: Vec::new(),
                external_readonly: true,
                needs_human: false,
                milestone_id: None,
                from_github_sync: false,
                allow_checks_event: false,
            })
            .await
            .unwrap();
        hub.store
            .claim_item(ClaimItem {
                item_id: task.id.clone(),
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
        let item = hub.sync("aaaa1111", "CONFLICTING", false).await;
        assert_eq!(item.id, task.id);
        assert_eq!(hub.wakes(&item).await[0].mentions, [expected]);
    }
}
