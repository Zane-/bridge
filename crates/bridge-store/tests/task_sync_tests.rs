//! Applying an export of a project's task files.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::assert_is_empty)]

use bridge_core::{
    ApplyTaskExport, BridgeError, BridgeResult, BridgeStore, ClaimItem, CreateItem,
    CreateMilestone, DroppedBlocker, HubEvent, ItemFilter, ItemKind, ItemStatus, Priority,
    ReadMessagesFilter, TaskSyncReport, UpdateItem, UpsertProject, WorkItem, parse_task_export,
};
use bridge_store::SqliteStore;
use serde_json::{Value, json};

const FIRST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECOND: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

async fn store() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    for slug in ["penny", "other"] {
        let project: UpsertProject =
            serde_json::from_value(json!({ "slug": slug, "name": slug })).unwrap();
        store.upsert_project(project).await.unwrap();
    }
    store
}

fn task(id: &str, status: &str, blocked_by: &[&str]) -> Value {
    json!({
        "external_id": id, "title": format!("{id} — Task"), "kind": "task", "status": status,
        "priority": "P1", "milestone": null, "blocked_by": blocked_by, "prs": [],
        "path": format!("docs/tasks/{id}.md"), "type": "feature", "subsystem": null,
        "tags": [], "create": true
    })
}

async fn sync_with(
    store: &SqliteStore,
    commit: &str,
    milestones: Value,
    items: Vec<Value>,
) -> BridgeResult<TaskSyncReport> {
    let raw = json!({
        "format": "bridge-tasks/1", "commit": commit, "milestones": milestones, "items": items
    });
    let expected_commit = store
        .get_task_sync_state("penny")
        .await?
        .and_then(|state| state.commit);
    store
        .apply_task_export(ApplyTaskExport {
            project_slug: "penny".to_string(),
            export: parse_task_export(&raw.to_string())?,
            expected_commit,
        })
        .await
}

async fn sync(store: &SqliteStore, items: Vec<Value>) -> TaskSyncReport {
    sync_with(store, FIRST, json!([]), items).await.unwrap()
}

async fn all_items(store: &SqliteStore) -> Vec<WorkItem> {
    let filter = ItemFilter {
        project_slug: Some("penny".to_string()),
        ..Default::default()
    };
    store.list_items(filter).await.unwrap()
}

async fn item(store: &SqliteStore, external_id: &str) -> WorkItem {
    all_items(store)
        .await
        .into_iter()
        .find(|item| item.external_id.as_deref() == Some(external_id))
        .expect(external_id)
}

/// An item made in Bridge, as Penny's first 96 were.
async fn by_hand(store: &SqliteStore, project: &str, external_id: Option<&str>) -> WorkItem {
    let input = CreateItem {
        project_slug: project.to_string(),
        external_id: external_id.map(ToString::to_string),
        title: "Made by hand".to_string(),
        kind: ItemKind::Task,
        status: Some(ItemStatus::Ready),
        priority: Priority::P3,
        description: "Notes from Bridge".to_string(),
        author_id: "opus-mac".to_string(),
        author_model: Some("claude".to_string()),
        pr_number: None,
        pr_url: None,
        branch: None,
        head_sha: None,
        checks_status: None,
        is_draft: false,
        is_fork: false,
        parent_id: None,
        blocked_by: Vec::new(),
        acceptance_criteria: Vec::new(),
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        from_github_sync: false,
        allow_checks_event: false,
    };
    store.create_item(input).await.unwrap()
}

async fn claim(store: &SqliteStore, item: &WorkItem, agent: &str) {
    store
        .claim_item(ClaimItem {
            item_id: item.id.clone(),
            agent_id: agent.to_string(),
            lease_secs: None,
            note: Some("working on it".to_string()),
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .unwrap();
}

async fn messages(store: &SqliteStore, item: &WorkItem) -> usize {
    let filter = ReadMessagesFilter {
        project_slug: Some("penny".to_string()),
        channel: Some(format!("item:{}", item.id)),
        ..Default::default()
    };
    store.read_messages(filter).await.unwrap().len()
}

#[tokio::test]
async fn creates_tasks_and_links_blockers_listed_later() {
    let store = store().await;
    let mut skipped = task("P3", "ready", &[]);
    skipped["create"] = json!(false);
    let report = sync(
        &store,
        vec![
            task("P1", "blocked", &["P2", "P3", "P2"]),
            task("P2", "ready", &[]),
            skipped,
        ],
    )
    .await;

    assert_eq!((report.created, report.updated), (2, 0));
    assert_eq!((report.unchanged, report.not_created), (0, 1));
    assert_eq!(
        report.dropped_blockers,
        vec![DroppedBlocker {
            task: "P1".to_string(),
            blocker: "P3".to_string()
        }]
    );
    let (first, second) = (item(&store, "P1").await, item(&store, "P2").await);
    assert_eq!(first.blocked_by, vec![second.id]);
    assert!(first.external_readonly);
    assert_eq!(first.author_id, "bridge");
    assert!(first.description.contains("docs/tasks/P1.md"));
}

#[tokio::test]
async fn adopts_items_and_milestones_made_by_hand() {
    let store = store().await;
    let existing = by_hand(&store, "penny", Some("P1")).await;
    // The same ID in another project is another project's task.
    let elsewhere = by_hand(&store, "other", Some("P1")).await;
    for title in ["M1 — Old name", "M10 — Later"] {
        store
            .create_milestone(CreateMilestone {
                project_slug: "penny".to_string(),
                title: title.to_string(),
                description: "Written in Bridge".to_string(),
                status: None,
                target_date: None,
                sort_order: Some(5),
                auto_drive: false,
                created_by: "zane".to_string(),
            })
            .await
            .unwrap();
    }
    let milestones = json!([
        { "external_id": "M1", "title": "M1 — New name", "sort_order": 1 },
        { "external_id": "M2", "title": "M2 — Second", "sort_order": 2 }
    ]);
    let mut exported = task("P1", "in_progress", &[]);
    exported["milestone"] = json!("M1");
    let report = sync_with(&store, FIRST, milestones.clone(), vec![exported.clone()])
        .await
        .unwrap();

    assert_eq!((report.created, report.updated), (0, 1));
    assert_eq!(
        (report.milestones_created, report.milestones_updated),
        (1, 1)
    );
    let stored = store.list_milestones("penny").await.unwrap();
    let titles: Vec<&str> = stored.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(titles, ["M1 — New name", "M2 — Second", "M10 — Later"]);
    assert_eq!(stored[0].description, "Written in Bridge");

    let adopted = item(&store, "P1").await;
    assert_eq!(adopted.id, existing.id);
    assert_eq!(adopted.title, "P1 — Task");
    assert_eq!(adopted.status, ItemStatus::InProgress);
    assert_eq!(adopted.priority, Priority::P1);
    assert_eq!(adopted.milestone_id.as_deref(), Some(stored[0].id.as_str()));
    assert!(adopted.external_readonly);
    // Bridge's own fields stay.
    assert_eq!(adopted.description, "Notes from Bridge");
    assert_eq!(adopted.author_id, "opus-mac");
    assert_eq!(
        store.get_item(&elsewhere.id).await.unwrap(),
        Some(elsewhere)
    );

    // Renamed in the files: now matched by ID, not by title.
    let renamed = json!([{ "external_id": "M1", "title": "Renamed", "sort_order": 1 }]);
    let report = sync_with(&store, SECOND, renamed, vec![exported])
        .await
        .unwrap();
    assert_eq!(
        (report.milestones_created, report.milestones_updated),
        (0, 1)
    );

    // No milestone in the file takes the task off the one it had.
    sync(&store, vec![task("P1", "in_progress", &[])]).await;
    assert_eq!(item(&store, "P1").await.milestone_id, None);
}

#[tokio::test]
async fn applying_the_same_export_again_changes_nothing() {
    let store = store().await;
    let milestones = json!([{ "external_id": "M1", "title": "M1 — First", "sort_order": 1 }]);
    let mut second = task("P2", "blocked", &["P1"]);
    second["milestone"] = json!("M1");
    let items = vec![task("P1", "ready", &[]), second];
    sync_with(&store, FIRST, milestones.clone(), items.clone())
        .await
        .unwrap();
    let before = all_items(&store).await;
    let mut events = store.subscribe();

    let report = sync_with(&store, FIRST, milestones, items).await.unwrap();
    assert_eq!(report.unchanged, 2);
    assert_eq!((report.created, report.updated), (0, 0));
    assert_eq!(
        (report.milestones_created, report.milestones_updated),
        (0, 0)
    );
    assert_eq!(all_items(&store).await, before);
    assert!(events.try_recv().is_err(), "nothing changed to broadcast");
}

#[tokio::test]
async fn keeps_claims_and_review_states() {
    let store = store().await;
    sync(
        &store,
        vec![task("P1", "ready", &[]), task("P2", "ready", &[])],
    )
    .await;
    let reviewed = item(&store, "P1").await;
    claim(&store, &reviewed, "neon-mac").await;
    // What opening a pull request for the task records.
    store
        .update_item(
            &reviewed.id,
            UpdateItem {
                status: Some(ItemStatus::Approved),
                pr_number: Some(7),
                branch: Some("bridge/neon-mac/p1".to_string()),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let mut renamed = task("P1", "ready", &[]);
    renamed["title"] = json!("P1 — Renamed");
    sync(&store, vec![renamed, task("P2", "ready", &[])]).await;
    let after = item(&store, "P1").await;
    assert_eq!(after.title, "P1 — Renamed");
    assert_eq!(after.status, ItemStatus::Approved);
    assert_eq!(after.assignee_id.as_deref(), Some("neon-mac"));
    assert_eq!(after.lease_note.as_deref(), Some("working on it"));
    assert_eq!(after.pr_number, Some(7));
    assert_eq!(after.branch.as_deref(), Some("bridge/neon-mac/p1"));

    sync(
        &store,
        vec![task("P1", "closed", &[]), task("P2", "ready", &[])],
    )
    .await;
    assert_eq!(item(&store, "P1").await.status, ItemStatus::Closed);
    // The file is the source of truth, so a task it reopens is open again.
    sync(
        &store,
        vec![task("P1", "ready", &[]), task("P2", "ready", &[])],
    )
    .await;
    assert_eq!(item(&store, "P1").await.status, ItemStatus::Ready);
}

#[tokio::test]
async fn reversing_a_dependency_is_not_a_cycle_but_a_real_one_changes_nothing() {
    let store = store().await;
    sync(
        &store,
        vec![task("P1", "blocked", &["P2"]), task("P2", "ready", &[])],
    )
    .await;
    sync(
        &store,
        vec![task("P1", "ready", &[]), task("P2", "blocked", &["P1"])],
    )
    .await;
    assert_eq!(
        item(&store, "P2").await.blocked_by,
        vec![item(&store, "P1").await.id]
    );
    let before = all_items(&store).await;

    let looped = vec![
        task("P1", "blocked", &["P2"]),
        task("P2", "blocked", &["P1"]),
        task("P3", "ready", &[]),
    ];
    let err = sync_with(&store, SECOND, json!([]), looped).await;
    assert!(matches!(err, Err(BridgeError::InvalidInput(_))), "{err:?}");
    assert_eq!(all_items(&store).await, before);
    let state = store.get_task_sync_state("penny").await.unwrap().unwrap();
    assert_eq!(state.commit.as_deref(), Some(FIRST));
}

#[tokio::test]
async fn refuses_to_guess_between_items_or_overwrite_a_newer_sync() {
    let store = store().await;
    sync(&store, vec![task("P1", "ready", &[])]).await;
    let stale = ApplyTaskExport {
        project_slug: "penny".to_string(),
        export: parse_task_export(
            &json!({ "format": "bridge-tasks/1", "commit": SECOND, "items": [] }).to_string(),
        )
        .unwrap(),
        expected_commit: None,
    };
    let err = store.apply_task_export(stale.clone()).await;
    assert!(matches!(err, Err(BridgeError::Conflict(_))), "{err:?}");

    let unknown = ApplyTaskExport {
        project_slug: "nope".to_string(),
        ..stale
    };
    let err = store.apply_task_export(unknown).await;
    assert!(matches!(err, Err(BridgeError::NotFound(_))), "{err:?}");

    by_hand(&store, "penny", Some("P1")).await;
    let err = sync_with(&store, SECOND, json!([]), vec![task("P1", "closed", &[])]).await;
    assert!(matches!(err, Err(BridgeError::Conflict(_))), "{err:?}");
}

#[tokio::test]
async fn reports_what_the_files_no_longer_mention_and_deletes_nothing() {
    let store = store().await;
    by_hand(&store, "penny", Some("X1")).await;
    sync(
        &store,
        vec![
            task("P1", "ready", &[]),
            task("P2", "ready", &[]),
            task("P3", "closed", &[]),
        ],
    )
    .await;
    let report = sync(&store, vec![task("P1", "ready", &[])]).await;
    // Not X1, which was never synced, nor P3, which is done.
    assert_eq!(report.missing, vec!["P2".to_string()]);
    assert_eq!(all_items(&store).await.len(), 4);
    assert_eq!(item(&store, "P2").await.status, ItemStatus::Ready);
}

#[tokio::test]
async fn drops_blockers_past_the_limit() {
    let store = store().await;
    let names: Vec<String> = (0..22).map(|n| format!("B{n:02}")).collect();
    let mut items: Vec<Value> = names.iter().map(|n| task(n, "ready", &[])).collect();
    let blockers: Vec<&str> = names.iter().map(String::as_str).collect();
    items.push(task("P1", "blocked", &blockers));
    let report = sync(&store, items).await;
    let dropped: Vec<&str> = report
        .dropped_blockers
        .iter()
        .map(|d| d.blocker.as_str())
        .collect();
    assert_eq!(dropped, ["B20", "B21"]);
    assert_eq!(item(&store, "P1").await.blocked_by.len(), 20);
}

#[tokio::test]
async fn finishing_a_task_wakes_who_waits_on_it_but_not_importers() {
    let store = store().await;
    // Adopted, so it still has the author that imported it.
    by_hand(&store, "penny", Some("P2")).await;
    sync(
        &store,
        vec![
            task("P1", "ready", &[]),
            task("P2", "blocked", &["P1"]),
            task("P3", "blocked", &["P1"]),
        ],
    )
    .await;
    let blocker = item(&store, "P1").await;
    let native = by_hand(&store, "penny", None).await;
    store
        .update_item(
            &native.id,
            UpdateItem {
                status: Some(ItemStatus::Blocked),
                blocked_by: Some(vec![blocker.id.clone()]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    claim(&store, &item(&store, "P3").await, "neon-mac").await;
    let mut events = store.subscribe();

    // The export only lists open blockers, so P1 disappears from both lists as it closes.
    let report = sync(
        &store,
        vec![
            task("P1", "closed", &[]),
            task("P2", "ready", &[]),
            task("P3", "ready", &[]),
        ],
    )
    .await;
    assert_eq!(report.updated, 3);
    assert_eq!(messages(&store, &item(&store, "P2").await).await, 0);
    assert_eq!(messages(&store, &item(&store, "P3").await).await, 1);
    let native = store.get_item(&native.id).await.unwrap().unwrap();
    assert_eq!(native.status, ItemStatus::Ready);
    assert_eq!(messages(&store, &native).await, 1);

    let mut broadcast = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let HubEvent::ItemUpdated(item) = event {
            broadcast.push(item);
        }
    }
    assert_eq!(broadcast.len(), 4, "the native item changed too");
    assert!(
        broadcast
            .iter()
            .all(|item| item.external_id.is_none() || item.blocked_by.is_empty())
    );
}

#[tokio::test]
async fn pings_once_however_many_blockers_finish_and_not_while_others_remain() {
    let store = store().await;
    let open = |status| {
        vec![
            task("P1", status, &[]),
            task("P2", status, &[]),
            task("P3", "ready", &[]),
        ]
    };
    let mut before = open("ready");
    before.push(task("BOTH", "blocked", &["P1", "P2"]));
    before.push(task("MORE", "blocked", &["P1"]));
    before.push(task("ELSEWHERE", "blocked", &["P1"]));
    before.push(task("HELD", "blocked", &["P1"]));
    sync(&store, before).await;
    for id in ["BOTH", "MORE", "ELSEWHERE", "HELD"] {
        claim(&store, &item(&store, id).await, "neon-mac").await;
    }

    let mut after = open("closed");
    after.push(task("BOTH", "ready", &[]));
    // Gains a blocker as the old one finishes.
    after.push(task("MORE", "blocked", &["P3"]));
    // Waits on something Bridge has no item for.
    after.push(task("ELSEWHERE", "ready", &["ROADMAP"]));
    // The file holds it back for a reason of its own.
    after.push(task("HELD", "blocked", &[]));
    sync(&store, after).await;

    assert_eq!(messages(&store, &item(&store, "BOTH").await).await, 1);
    for id in ["MORE", "ELSEWHERE", "HELD"] {
        assert_eq!(messages(&store, &item(&store, id).await).await, 0, "{id}");
    }
}

#[tokio::test]
async fn a_blocker_change_refreshes_its_milestone() {
    let store = store().await;
    let milestones = json!([{ "external_id": "M1", "title": "M1 — First", "sort_order": 1 }]);
    let waiting = |blocked_by: &[&str]| {
        let mut waiting = task("P2", "ready", blocked_by);
        waiting["milestone"] = json!("M1");
        vec![task("P1", "ready", &[]), waiting]
    };
    sync_with(&store, FIRST, milestones.clone(), waiting(&[]))
        .await
        .unwrap();
    let milestone = item(&store, "P2").await.milestone_id.unwrap();
    let mut events = store.subscribe();

    sync_with(&store, FIRST, milestones, waiting(&["P1"]))
        .await
        .unwrap();

    let mut refreshed = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let HubEvent::MilestoneUpdated(updated) = event {
            refreshed.push(updated.id);
        }
    }
    assert_eq!(refreshed, vec![milestone]);
}

#[tokio::test]
async fn refuses_an_export_that_skipped_parsing() {
    let store = store().await;
    let raw = json!({
        "format": "bridge-tasks/1", "commit": FIRST, "items": [task("P1", "ready", &[])]
    });
    let mut export = parse_task_export(&raw.to_string()).unwrap();
    export.items.push(export.items[0].clone());
    let input = ApplyTaskExport {
        project_slug: "penny".to_string(),
        export,
        expected_commit: None,
    };
    let err = store.apply_task_export(input).await;
    assert!(matches!(err, Err(BridgeError::InvalidInput(_))), "{err:?}");
    assert!(all_items(&store).await.is_empty());
}

#[tokio::test]
async fn a_failure_is_recorded_until_the_next_success() {
    let store = store().await;
    assert!(store.get_task_sync_state("penny").await.unwrap().is_none());
    store
        .record_task_sync_error("penny", "command failed")
        .await
        .unwrap();
    let state = store.get_task_sync_state("penny").await.unwrap().unwrap();
    assert_eq!(state.last_error.as_deref(), Some("command failed"));
    assert_eq!(state.commit, None);

    let report = sync(&store, vec![task("P1", "ready", &[])]).await;
    let state = store.get_task_sync_state("penny").await.unwrap().unwrap();
    assert_eq!(state.last_error, None);
    assert_eq!(state.report, Some(report));

    store
        .record_task_sync_error("penny", "again")
        .await
        .unwrap();
    let state = store.get_task_sync_state("penny").await.unwrap().unwrap();
    assert_eq!(state.last_error.as_deref(), Some("again"));
    assert_eq!(state.commit.as_deref(), Some(FIRST));
    assert!(state.report.is_some());
}
