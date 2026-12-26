//! Integration tests for `SqliteStore` resource locks and cross-model review queues.

use collab_core::{
    AcquireLock, CollabError, CollabStore, CreateItem, FindingSeverity, ItemKind, ItemStatus,
    Priority, ReleaseLock, ReviewFinding, ReviewQueueFilter, ReviewVerdict, SubmitReview,
    UpdateItem, WorkItem,
};
use collab_store::SqliteStore;

fn pr_item(
    title: &str,
    author_id: &str,
    author_model: &str,
    pr_number: u64,
    head_sha: &str,
) -> CreateItem {
    CreateItem {
        project_slug: "penny".to_string(),
        external_id: None,
        title: title.to_string(),
        kind: ItemKind::Pr,
        status: Some(ItemStatus::InReview),
        priority: Priority::P1,
        description: String::new(),
        author_id: author_id.to_string(),
        author_model: Some(author_model.to_string()),
        pr_number: Some(pr_number),
        pr_url: None,
        branch: None,
        head_sha: Some(head_sha.to_string()),
        checks_status: Some("green".to_string()),
    }
}

#[tokio::test]
async fn resource_locks_contention_renewal_expiry_and_release() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let lock = store
        .acquire_lock(AcquireLock {
            project_slug: "collab".to_string(),
            resource: "main-merge".to_string(),
            holder_id: "agent-a".to_string(),
            reason: Some("merging PR #1".to_string()),
            ttl_secs: Some(300),
            force: false,
        })
        .await
        .expect("acquire lock");
    assert_eq!(lock.holder_id, "agent-a");

    // Another agent receives LockHeld with holder and reason.
    let held = store
        .acquire_lock(AcquireLock {
            project_slug: "collab".to_string(),
            resource: "main-merge".to_string(),
            holder_id: "agent-b".to_string(),
            reason: None,
            ttl_secs: Some(300),
            force: false,
        })
        .await;
    assert!(matches!(
        held,
        Err(CollabError::LockHeld { ref holder, ref reason, .. })
            if holder == "agent-a" && reason.as_deref() == Some("merging PR #1")
    ));

    // Same holder renews cleanly; wrong holder cannot release without force.
    let renewed = store
        .acquire_lock(AcquireLock {
            project_slug: "collab".to_string(),
            resource: "main-merge".to_string(),
            holder_id: "agent-a".to_string(),
            reason: Some("still merging".to_string()),
            ttl_secs: Some(600),
            force: false,
        })
        .await
        .expect("renew lock");
    assert_eq!(renewed.reason.as_deref(), Some("still merging"));

    assert!(matches!(
        store
            .release_lock(ReleaseLock {
                project_slug: "collab".to_string(),
                resource: "main-merge".to_string(),
                holder_id: "agent-b".to_string(),
                force: false,
            })
            .await,
        Err(CollabError::Forbidden)
    ));

    // Active lock appears in list_locks; expired lock (ttl = 0) does not and can be re-acquired.
    store
        .acquire_lock(AcquireLock {
            project_slug: "collab".to_string(),
            resource: "expired-res".to_string(),
            holder_id: "agent-c".to_string(),
            reason: None,
            ttl_secs: Some(0),
            force: false,
        })
        .await
        .expect("acquire zero-ttl lock");
    let active = store.list_locks(Some("collab")).await.expect("list locks");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].resource, "main-merge");

    // Release returns true once, then false when absent.
    assert!(
        store
            .release_lock(ReleaseLock {
                project_slug: "collab".to_string(),
                resource: "main-merge".to_string(),
                holder_id: "agent-a".to_string(),
                force: false,
            })
            .await
            .expect("release lock")
    );
    assert!(
        !store
            .release_lock(ReleaseLock {
                project_slug: "collab".to_string(),
                resource: "main-merge".to_string(),
                holder_id: "agent-a".to_string(),
                force: false,
            })
            .await
            .expect("second release returns false")
    );
}

#[tokio::test]
async fn reviews_verdict_transitions_and_findings_roundtrip() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let item = store
        .create_item(pr_item(
            "Claude PR",
            "opus-1",
            "claude-opus-4-6",
            10,
            "sha-1",
        ))
        .await
        .expect("create item");

    // Commented preserves current status.
    store
        .submit_review(SubmitReview {
            item_id: item.id.clone(),
            reviewer_id: "observer".to_string(),
            reviewer_model: Some("gemini-2.5-pro".to_string()),
            head_sha: "sha-1".to_string(),
            verdict: ReviewVerdict::Commented,
            summary: "Looks mostly good".to_string(),
            findings: vec![],
            github_comment_url: None,
        })
        .await
        .expect("comment review");
    assert_eq!(
        store
            .get_item(&item.id)
            .await
            .expect("get")
            .expect("some")
            .status,
        ItemStatus::InReview
    );

    // ChangesRequested persists findings JSON and transitions item to ChangesRequested.
    let finding = ReviewFinding {
        severity: FindingSeverity::High,
        file_line: "src/store.rs:42".to_string(),
        summary: "Acquire lock in tx".to_string(),
        trace: Some("claim -> update".to_string()),
        fix: Some("Use BEGIN IMMEDIATE".to_string()),
    };
    store
        .submit_review(SubmitReview {
            item_id: item.id.clone(),
            reviewer_id: "neon-1".to_string(),
            reviewer_model: Some("gemini-2.5-pro".to_string()),
            head_sha: "sha-1".to_string(),
            verdict: ReviewVerdict::ChangesRequested,
            summary: "Fix lock ordering".to_string(),
            findings: vec![finding.clone()],
            github_comment_url: Some("https://github.com/org/penny/pull/10#comment-1".to_string()),
        })
        .await
        .expect("changes requested review");
    assert_eq!(
        store
            .get_item(&item.id)
            .await
            .expect("get")
            .expect("some")
            .status,
        ItemStatus::ChangesRequested
    );

    // Approved transitions item to Approved.
    store
        .submit_review(SubmitReview {
            item_id: item.id.clone(),
            reviewer_id: "neon-1".to_string(),
            reviewer_model: Some("gemini-2.5-pro".to_string()),
            head_sha: "sha-2".to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "LGTM".to_string(),
            findings: vec![],
            github_comment_url: None,
        })
        .await
        .expect("approved review");
    assert_eq!(
        store
            .get_item(&item.id)
            .await
            .expect("get")
            .expect("some")
            .status,
        ItemStatus::Approved
    );

    let reviews = store.list_reviews(&item.id).await.expect("list reviews");
    assert_eq!(reviews.len(), 3);
    assert_eq!(reviews[0].verdict, ReviewVerdict::Commented);
    assert_eq!(reviews[1].verdict, ReviewVerdict::ChangesRequested);
    assert_eq!(reviews[1].findings, vec![finding]);
    assert_eq!(reviews[2].verdict, ReviewVerdict::Approved);
}

fn review_input(
    item_id: &str,
    reviewer_id: &str,
    head_sha: &str,
    verdict: ReviewVerdict,
) -> SubmitReview {
    SubmitReview {
        item_id: item_id.to_string(),
        reviewer_id: reviewer_id.to_string(),
        reviewer_model: Some("gemini-2.5-pro".to_string()),
        head_sha: head_sha.to_string(),
        verdict,
        summary: format!("{verdict:?}"),
        findings: vec![],
        github_comment_url: None,
    }
}

#[tokio::test]
async fn review_queue_cross_model_and_stale_sha_detection() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let claude_pr = store
        .create_item(pr_item(
            "Claude PR",
            "opus-1",
            "claude-opus-4-6",
            10,
            "sha-1",
        ))
        .await
        .expect("create claude pr");
    let gemini_pr = store
        .create_item(pr_item(
            "Gemini PR",
            "neon-1",
            "gemini-2.5-pro",
            11,
            "sha-g1",
        ))
        .await
        .expect("create gemini pr");

    // Cross-model filter excludes same model family via case-insensitive substring match.
    let claude_queue = store
        .review_queue(ReviewQueueFilter {
            project_slug: Some("penny".to_string()),
            reviewer_id: Some("claude-reviewer".to_string()),
            reviewer_model: Some("Claude".to_string()),
            prefer_cross_model: true,
            limit: None,
        })
        .await
        .expect("claude queue");
    assert_eq!(claude_queue.len(), 1);
    assert_eq!(claude_queue[0].id, gemini_pr.id);

    // Once neon-1 reviews sha-1, claude_pr leaves neon-1's queue until head_sha advances.
    store
        .submit_review(review_input(
            &claude_pr.id,
            "neon-1",
            "sha-1",
            ReviewVerdict::ChangesRequested,
        ))
        .await
        .expect("changes requested");

    let neon_filter = ReviewQueueFilter {
        project_slug: Some("penny".to_string()),
        reviewer_id: Some("neon-1".to_string()),
        reviewer_model: Some("gemini-2.5-pro".to_string()),
        prefer_cross_model: true,
        limit: None,
    };
    let neon_before = store
        .review_queue(neon_filter.clone())
        .await
        .expect("before");
    assert_eq!(neon_before, Vec::<WorkItem>::new());

    store
        .update_item(
            &claude_pr.id,
            UpdateItem {
                head_sha: Some("sha-2".to_string()),
                status: Some(ItemStatus::InReview),
                ..Default::default()
            },
        )
        .await
        .expect("bump sha");

    let neon_after = store.review_queue(neon_filter).await.expect("after");
    assert_eq!(neon_after.len(), 1);
    assert_eq!(neon_after[0].id, claude_pr.id);

    // Non-stale Approved verdict on sha-2 excludes claude_pr even if status is InReview.
    store
        .submit_review(review_input(
            &claude_pr.id,
            "neon-1",
            "sha-2",
            ReviewVerdict::Approved,
        ))
        .await
        .expect("approve sha-2");
    store
        .update_item(
            &claude_pr.id,
            UpdateItem {
                status: Some(ItemStatus::InReview),
                ..Default::default()
            },
        )
        .await
        .expect("revert status without advancing sha");

    let fresh_approved = store
        .review_queue(ReviewQueueFilter {
            project_slug: Some("penny".to_string()),
            reviewer_id: Some("third-reviewer".to_string()),
            ..Default::default()
        })
        .await
        .expect("queue with fresh approval");
    assert!(fresh_approved.iter().all(|i| i.id != claude_pr.id));
}
