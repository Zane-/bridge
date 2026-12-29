//! Tracking review findings from open to fixed or dismissed.

#![allow(clippy::expect_used)]

use bridge_core::{
    BridgeError, BridgeStore, CreateItem, FindingSeverity, FindingState, HubEvent, ItemKind,
    ItemStatus, MAX_FINDING_NOTE_CHARS, ReviewFinding, ReviewRecord, ReviewVerdict, SubmitReview,
    UpdateFinding,
};
use bridge_store::SqliteStore;

fn finding(summary: &str) -> ReviewFinding {
    ReviewFinding {
        severity: FindingSeverity::High,
        file_line: "src/lib.rs:1".to_string(),
        summary: summary.to_string(),
        trace: None,
        fix: None,
    }
}

async fn item(store: &SqliteStore) -> String {
    let input: CreateItem = serde_json::from_value(serde_json::json!({
        "project_slug": "penny",
        "title": "PR",
        "kind": ItemKind::Pr,
        "status": ItemStatus::InReview,
        "author_id": "opus",
        "head_sha": "sha-1",
    }))
    .expect("create input");
    store.create_item(input).await.expect("item").id
}

async fn review(store: &SqliteStore, item_id: &str, findings: &[&str]) -> ReviewRecord {
    store
        .submit_review(SubmitReview {
            item_id: item_id.to_string(),
            reviewer_id: "neon".to_string(),
            reviewer_model: None,
            head_sha: "sha-1".to_string(),
            verdict: ReviewVerdict::ChangesRequested,
            summary: "Needs work".to_string(),
            findings: findings.iter().map(|text| finding(text)).collect(),
            github_comment_url: None,
            from_github_sync: false,
        })
        .await
        .expect("review")
}

fn update(
    review: &ReviewRecord,
    index: usize,
    state: FindingState,
    note: Option<&str>,
    by: &str,
) -> UpdateFinding {
    UpdateFinding {
        item_id: review.item_id.clone(),
        review_id: review.id.clone(),
        index,
        state,
        note: note.map(ToString::to_string),
        updated_by: by.to_string(),
    }
}

#[tokio::test]
async fn findings_start_open_and_are_marked_one_at_a_time() {
    let store = SqliteStore::open_in_memory().expect("open");
    let item_id = item(&store).await;
    let first = review(&store, &item_id, &["a", "b"]).await;
    let second = review(&store, &item_id, &["c"]).await;
    assert_eq!(first.open_findings(), 2);

    store
        .update_finding(update(
            &first,
            1,
            FindingState::Fixed,
            Some("abc123"),
            "opus",
        ))
        .await
        .expect("fix");
    let dismissed = store
        .update_finding(update(
            &second,
            0,
            FindingState::Dismissed,
            Some("  by design "),
            "zane",
        ))
        .await
        .expect("dismiss");
    assert_eq!(
        dismissed.finding_updates[0].note.as_deref(),
        Some("by design")
    );

    let listed = store.list_reviews(&item_id).await.expect("list");
    assert_eq!(store.list_all_reviews().await.expect("all"), listed);
    assert_eq!(listed[0].finding_state(0), FindingState::Open);
    assert_eq!(listed[0].finding_state(1), FindingState::Fixed);
    assert_eq!(listed[0].open_findings(), 1);
    assert_eq!(listed[1].open_findings(), 0);
    // What the reviewer wrote is untouched, and so is the outcome of the review.
    assert_eq!(listed[0].findings, first.findings);
    assert_eq!(listed[0].verdict, ReviewVerdict::ChangesRequested);
    let stored = store.get_item(&item_id).await.expect("get").expect("item");
    assert_eq!(stored.status, ItemStatus::ChangesRequested);

    let reopened = store
        .update_finding(update(&first, 1, FindingState::Open, None, "neon"))
        .await
        .expect("reopen");
    assert_eq!(reopened.open_findings(), 2);
    assert_eq!(reopened.finding_updates[0].updated_by, "neon");
    assert_eq!(reopened.finding_updates[0].note, None);
}

#[tokio::test]
async fn bad_updates_are_refused_and_change_nothing() {
    let store = SqliteStore::open_in_memory().expect("open");
    let item_id = item(&store).await;
    let other_item = item(&store).await;
    let rev = review(&store, &item_id, &["a"]).await;

    let too_long = "x".repeat(MAX_FINDING_NOTE_CHARS + 1);
    for note in [None, Some("  "), Some(too_long.as_str())] {
        let result = store
            .update_finding(update(&rev, 0, FindingState::Dismissed, note, "opus"))
            .await;
        assert!(
            matches!(result, Err(BridgeError::InvalidInput(_))),
            "{result:?}"
        );
    }

    let past_end = update(&rev, 1, FindingState::Fixed, None, "opus");
    let mut wrong_item = update(&rev, 0, FindingState::Fixed, None, "opus");
    wrong_item.item_id = other_item;
    let mut no_review = update(&rev, 0, FindingState::Fixed, None, "opus");
    no_review.review_id = "missing".to_string();
    for input in [past_end, wrong_item, no_review] {
        let result = store.update_finding(input).await;
        assert!(
            matches!(result, Err(BridgeError::NotFound(_))),
            "{result:?}"
        );
    }
    let listed = store.list_reviews(&item_id).await.expect("list");
    assert_eq!(listed, vec![rev]);
}

#[tokio::test]
async fn an_update_refreshes_the_item_without_looking_like_a_new_review() {
    let store = SqliteStore::open_in_memory().expect("open");
    let item_id = item(&store).await;
    let rev = review(&store, &item_id, &["a"]).await;
    let mut events = store.subscribe();

    let fixed = store
        .update_finding(update(&rev, 0, FindingState::Fixed, Some("abc"), "opus"))
        .await
        .expect("fix");
    // Saying it again keeps the first record and tells nobody.
    let again = store
        .update_finding(update(&rev, 0, FindingState::Fixed, None, "someone-else"))
        .await
        .expect("again");
    assert_eq!(again, fixed);

    let event = events.try_recv().expect("one event");
    assert!(
        matches!(&event, HubEvent::ItemUpdated(item) if item.id == item_id),
        "{event:?}"
    );
    assert!(events.try_recv().is_err());
}
