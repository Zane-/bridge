//! Daily report index, settings, merge times and per-agent turn counts.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::assert_is_empty)]

use bridge_core::{
    BridgeError, BridgeStore, ProjectFilesQuery, ReportSettings, SaveDailyReport,
    UpdateReportSettings,
};
use bridge_store::SqliteStore;
use serde_json::{from_value, json};

fn report(regenerate: bool, markdown: &str) -> SaveDailyReport {
    SaveDailyReport {
        project_slug: "bridge".to_string(),
        report_date: "2026-03-04".to_string(),
        window_start: "2026-03-03T08:00:00.000Z".to_string(),
        window_end: "2026-03-04T08:00:00.000Z".to_string(),
        summary: "0 merged".to_string(),
        markdown: markdown.to_string(),
        generated_by: "bridge".to_string(),
        regenerate,
    }
}

#[tokio::test]
async fn one_report_per_date_until_regenerated_and_each_revision_stays_in_files() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let (first, created) = store.save_daily_report(report(false, "one")).await.unwrap();
    assert!(created);
    assert_eq!(first.revision, 1);
    assert_eq!(first.filename, "daily-report-2026-03-04.md");

    let (again, created) = store.save_daily_report(report(false, "two")).await.unwrap();
    assert!(!created);
    assert_eq!(again, first);

    store
        .set_daily_report_message(&first.attachment_id, 7)
        .await
        .unwrap();
    let (second, created) = store.save_daily_report(report(true, "two")).await.unwrap();
    assert!(created);
    assert_eq!(second.revision, 2);
    assert_eq!(second.filename, "daily-report-2026-03-04-r2.md");
    assert_eq!(second.message_seq, None, "a new revision is not yet posted");

    let listed = store.list_daily_reports("bridge", 10).await.unwrap();
    assert_eq!(listed, std::slice::from_ref(&second));
    assert!(
        store
            .list_daily_reports("other", 10)
            .await
            .unwrap()
            .is_empty()
    );
    let old = store.get_attachment(&first.attachment_id).await.unwrap();
    assert_eq!(old.data, b"one");
    assert_eq!(old.meta.content_type, "text/markdown");

    let files = store
        .list_project_files(ProjectFilesQuery {
            project_slug: "bridge".to_string(),
            ..ProjectFilesQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(files.total, 2);
}

#[tokio::test]
async fn settings_default_on_and_reject_bad_values() {
    let store = SqliteStore::open_in_memory().expect("open store");
    assert_eq!(
        store.get_report_settings("bridge").await.unwrap(),
        ReportSettings::defaults("bridge")
    );

    let update = |value| from_value::<UpdateReportSettings>(value).unwrap();
    let changed = store
        .update_report_settings(
            "bridge",
            update(json!({ "time_utc": "17:45", "channel": "#Ops" })),
        )
        .await
        .unwrap();
    assert_eq!(
        (
            changed.enabled,
            changed.time_utc.as_str(),
            changed.channel.as_str()
        ),
        (true, "17:45", "ops")
    );

    for bad in [
        json!({ "time_utc": "25:00" }),
        json!({ "channel": "item:1" }),
    ] {
        let result = store.update_report_settings("bridge", update(bad)).await;
        assert!(matches!(result, Err(BridgeError::InvalidInput(_))));
    }
    let off = store
        .update_report_settings("bridge", update(json!({ "enabled": false })))
        .await
        .unwrap();
    assert_eq!((off.enabled, off.time_utc.as_str()), (false, "17:45"));
}

#[tokio::test]
async fn merge_time_is_fixed_when_an_item_first_merges() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let item = store
        .create_item(
            from_value(json!({
                "project_slug": "bridge", "title": "t", "kind": "task", "author_id": "a"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let merged_since = async |since: &str| {
        store
            .list_items_merged_between("bridge", since, "9999")
            .await
            .unwrap()
    };
    assert!(merged_since("").await.is_empty());

    let merged = store
        .update_item(&item.id, from_value(json!({ "status": "merged" })).unwrap())
        .await
        .unwrap();
    assert_eq!(merged_since(&merged.updated_at).await.len(), 1);

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let edited = store
        .update_item(&item.id, from_value(json!({ "title": "renamed" })).unwrap())
        .await
        .unwrap();
    assert!(edited.updated_at > merged.updated_at);
    assert!(merged_since(&edited.updated_at).await.is_empty());
}

#[tokio::test]
async fn turns_are_counted_per_agent_within_the_window_and_project() {
    let store = SqliteStore::open_in_memory().expect("open store");
    for (agent, project, seq) in [("a", "bridge", 1), ("a", "bridge", 2), ("b", "other", 3)] {
        store
            .claim_dispatch(
                from_value(json!({
                    "agent_id": agent, "project_slug": project,
                    "scope_key": format!("item:{seq}"), "reply_channel": "general",
                    "runtime": "mock", "cwd": "/tmp", "trigger_seq": seq,
                    "trigger_source": "web", "trigger_author_id": "zane", "worker_id": "w"
                }))
                .unwrap(),
            )
            .await
            .unwrap();
    }

    let counts = store
        .count_dispatch_turns_by_agent("bridge", "", "9999")
        .await
        .unwrap();
    assert_eq!(counts.len(), 1);
    assert_eq!((counts[0].agent_id.as_str(), counts[0].turns), ("a", 2));
    assert!(
        store
            .count_dispatch_turns_by_agent("bridge", "9999", "9999")
            .await
            .unwrap()
            .is_empty()
    );
}
