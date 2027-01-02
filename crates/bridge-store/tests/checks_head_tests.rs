//! A checks verdict belongs to one commit: moving a PR item's head must not carry it over.

#![allow(clippy::unwrap_used)]

use bridge_core::{
    BridgeStore, CreateItem, HubEvent, ItemKind, Priority, UpdateItem, UpsertProject,
};
use bridge_store::SqliteStore;
use tokio::sync::broadcast;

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
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: true,
            allow_checks_event: true,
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
                allow_checks_event: true,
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

fn drain_events(rx: &mut broadcast::Receiver<HubEvent>) -> Vec<HubEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

fn make_pr_create(
    project_slug: &str,
    pr_number: Option<u64>,
    head_sha: Option<&str>,
    checks_status: Option<&str>,
) -> CreateItem {
    CreateItem {
        project_slug: project_slug.to_string(),
        external_id: None,
        title: format!("PR {pr_number:?}"),
        kind: if pr_number.is_some() {
            ItemKind::Pr
        } else {
            ItemKind::Task
        },
        status: None,
        priority: Priority::P1,
        description: String::new(),
        author_id: "opus-mac".to_string(),
        author_model: None,
        pr_number,
        pr_url: None,
        branch: None,
        head_sha: head_sha.map(str::to_string),
        checks_status: checks_status.map(str::to_string),
        is_draft: false,
        is_fork: false,
        parent_id: None,
        blocked_by: Vec::new(),
        acceptance_criteria: Vec::new(),
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        from_github_sync: pr_number.is_some(),
        allow_checks_event: pr_number.is_some(),
    }
}

async fn setup_store(slugs: &[&str]) -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    for slug in slugs {
        store
            .upsert_project(UpsertProject {
                slug: (*slug).to_string(),
                name: (*slug).to_string(),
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
    store
}

#[tokio::test]
async fn pr_checks_changed_emits_on_create_and_skips_non_pr_or_blank_sha() {
    let store = setup_store(&["bridge"]).await;
    let mut rx = store.subscribe();

    let created = store
        .create_item(make_pr_create(
            "bridge",
            Some(10),
            Some("aaaa1111"),
            Some("pending"),
        ))
        .await
        .unwrap();
    let events = drain_events(&mut rx);
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], HubEvent::ItemUpdated(_)));
    assert_eq!(
        events[1],
        HubEvent::PrChecksChanged {
            project_slug: "bridge".to_string(),
            item_id: created.id,
            pr_number: 10,
            head_sha: "aaaa1111".to_string(),
            previous_status: None,
            new_status: "pending".to_string(),
        }
    );

    // Non-PR task with checks_status or PR with blank head_sha must not emit PrChecksChanged.
    store
        .create_item(make_pr_create(
            "bridge",
            None,
            Some("cccc3333"),
            Some("green"),
        ))
        .await
        .unwrap();
    store
        .create_item(make_pr_create(
            "bridge",
            Some(11),
            Some("   "),
            Some("failed"),
        ))
        .await
        .unwrap();
    let events = drain_events(&mut rx);
    assert!(
        events
            .iter()
            .all(|ev| !matches!(ev, HubEvent::PrChecksChanged { .. })),
        "unexpected PrChecksChanged for non-PR or blank head_sha: {events:?}"
    );
}

#[tokio::test]
async fn pr_checks_changed_emits_on_transitions_and_head_moves_without_duplicates() {
    let (store, id) = store_with_item(Some("pending")).await;
    let mut rx = store.subscribe();

    // Unchanged sync (same head_sha + checks_status) does NOT emit PrChecksChanged.
    store
        .update_item(
            &id,
            UpdateItem {
                head_sha: Some("aaaa1111".to_string()),
                checks_status: Some("pending".to_string()),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let events = drain_events(&mut rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], HubEvent::ItemUpdated(_)));

    // Unrelated title edit does NOT emit PrChecksChanged.
    store
        .update_item(
            &id,
            UpdateItem {
                title: Some("PR updated".to_string()),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let events = drain_events(&mut rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], HubEvent::ItemUpdated(_)));

    // Transitioning pending -> green on same head emits ItemUpdated then PrChecksChanged.
    store
        .update_item(
            &id,
            UpdateItem {
                checks_status: Some("green".to_string()),
                from_github_sync: true,
                allow_checks_event: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let events = drain_events(&mut rx);
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], HubEvent::ItemUpdated(_)));
    assert_eq!(
        events[1],
        HubEvent::PrChecksChanged {
            project_slug: "bridge".to_string(),
            item_id: id.clone(),
            pr_number: 1,
            head_sha: "aaaa1111".to_string(),
            previous_status: Some("pending".to_string()),
            new_status: "green".to_string(),
        }
    );

    // Advancing head_sha while checks_status stays "green" still emits for the new head.
    store
        .update_item(
            &id,
            UpdateItem {
                head_sha: Some("bbbb2222".to_string()),
                checks_status: Some("green".to_string()),
                from_github_sync: true,
                allow_checks_event: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let events = drain_events(&mut rx);
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], HubEvent::ItemUpdated(_)));
    assert_eq!(
        events[1],
        HubEvent::PrChecksChanged {
            project_slug: "bridge".to_string(),
            item_id: id,
            pr_number: 1,
            head_sha: "bbbb2222".to_string(),
            previous_status: Some("green".to_string()),
            new_status: "green".to_string(),
        }
    );
}

#[tokio::test]
async fn project_has_observed_ci_checks_tracks_non_empty_checks_per_project() {
    let store = setup_store(&["alpha", "beta"]).await;
    assert!(!store.project_has_observed_ci_checks("alpha").await.unwrap());
    assert!(!store.project_has_observed_ci_checks("").await.unwrap());

    // Item with None checks_status does not count.
    let item = store
        .create_item(make_pr_create("alpha", Some(1), Some("aaaa1111"), None))
        .await
        .unwrap();
    assert!(!store.project_has_observed_ci_checks("alpha").await.unwrap());

    // Whitespace-only checks_status does not count.
    store
        .update_item(
            &item.id,
            UpdateItem {
                checks_status: Some("   ".to_string()),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!store.project_has_observed_ci_checks("alpha").await.unwrap());

    // Non-empty checks_status marks alpha as having observed CI checks, but not beta.
    store
        .update_item(
            &item.id,
            UpdateItem {
                checks_status: Some("green".to_string()),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(store.project_has_observed_ci_checks("alpha").await.unwrap());
    assert!(!store.project_has_observed_ci_checks("beta").await.unwrap());
}

#[tokio::test]
async fn github_sync_without_allow_checks_event_suppresses_pr_checks_changed() {
    let store = setup_store(&["bridge"]).await;
    let mut rx = store.subscribe();

    let mut fork_create = make_pr_create("bridge", Some(42), Some("aaaa1111"), Some("failed"));
    fork_create.from_github_sync = true;
    fork_create.allow_checks_event = false;
    let item = store.create_item(fork_create).await.unwrap();
    let events = drain_events(&mut rx);
    assert!(
        events
            .iter()
            .all(|ev| !matches!(ev, HubEvent::PrChecksChanged { .. })),
        "fork create_item must not emit PrChecksChanged: {events:?}"
    );

    store
        .update_item(
            &item.id,
            UpdateItem {
                head_sha: Some("bbbb2222".to_string()),
                checks_status: Some("green".to_string()),
                from_github_sync: true,
                allow_checks_event: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let events = drain_events(&mut rx);
    assert!(
        events
            .iter()
            .all(|ev| !matches!(ev, HubEvent::PrChecksChanged { .. })),
        "fork update_item must not emit PrChecksChanged: {events:?}"
    );

    // Non-GitHub-synced internal update continues to emit PrChecksChanged by default.
    store
        .update_item(
            &item.id,
            UpdateItem {
                checks_status: Some("failed".to_string()),
                from_github_sync: false,
                allow_checks_event: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let events = drain_events(&mut rx);
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, HubEvent::PrChecksChanged { pr_number: 42, .. })),
        "internal non-GitHub-sync update should emit PrChecksChanged: {events:?}"
    );
}
