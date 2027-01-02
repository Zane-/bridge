//! Integration tests for `SqliteStore` resource locks and cross-model review queues.

use bridge_core::{
    AcquireLock, BridgeError, BridgeStore, CreateItem, FindingSeverity, ItemKind, ItemStatus,
    Priority, ReleaseLock, ReviewFinding, ReviewQueueFilter, ReviewVerdict, SubmitReview,
    UpdateItem, WorkItem,
};
use bridge_store::SqliteStore;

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
    }
}

#[tokio::test]
async fn resource_locks_contention_renewal_expiry_and_release() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let lock = store
        .acquire_lock(AcquireLock {
            project_slug: "bridge".to_string(),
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
            project_slug: "bridge".to_string(),
            resource: "main-merge".to_string(),
            holder_id: "agent-b".to_string(),
            reason: None,
            ttl_secs: Some(300),
            force: false,
        })
        .await;
    assert!(matches!(
        held,
        Err(BridgeError::LockHeld { ref holder, ref reason, .. })
            if holder == "agent-a" && reason.as_deref() == Some("merging PR #1")
    ));

    // Same holder renews cleanly; wrong holder cannot release without force.
    let renewed = store
        .acquire_lock(AcquireLock {
            project_slug: "bridge".to_string(),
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
                project_slug: "bridge".to_string(),
                resource: "main-merge".to_string(),
                holder_id: "agent-b".to_string(),
                force: false,
            })
            .await,
        Err(BridgeError::Forbidden)
    ));

    // Active lock appears in list_locks; expired lock (ttl = 0) does not and can be re-acquired.
    store
        .acquire_lock(AcquireLock {
            project_slug: "bridge".to_string(),
            resource: "expired-res".to_string(),
            holder_id: "agent-c".to_string(),
            reason: None,
            ttl_secs: Some(0),
            force: false,
        })
        .await
        .expect("acquire zero-ttl lock");
    let active = store.list_locks(Some("bridge")).await.expect("list locks");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].resource, "main-merge");

    // Release returns true once, then false when absent.
    assert!(
        store
            .release_lock(ReleaseLock {
                project_slug: "bridge".to_string(),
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
                project_slug: "bridge".to_string(),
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
            from_github_sync: false,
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
            from_github_sync: false,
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
            from_github_sync: false,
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
        from_github_sync: false,
    }
}

#[tokio::test]
async fn stored_reviews_remember_whether_github_sync_wrote_them() {
    let dir = std::env::temp_dir().join(format!("bridge-store-reviews-{}", uuid::Uuid::new_v4()));
    let path = dir.join("bridge.db");
    let synced_flags = async |store: &SqliteStore, item_id: &str| {
        let reviews = store.list_reviews(item_id).await.expect("reviews");
        let all = store.list_all_reviews().await.expect("all reviews");
        assert_eq!(reviews, all);
        reviews
            .iter()
            .map(|r| r.from_github_sync)
            .collect::<Vec<_>>()
    };

    let store = SqliteStore::open(&path).expect("open store");
    let item = store
        .create_item(pr_item("PR", "opus-1", "claude-opus-4-6", 30, "sha-1"))
        .await
        .expect("create item");
    for from_github_sync in [false, true] {
        let mut input = review_input(&item.id, "neon-1", "sha-1", ReviewVerdict::Approved);
        input.from_github_sync = from_github_sync;
        store.submit_review(input).await.expect("review");
    }
    assert_eq!(synced_flags(&store, &item.id).await, [false, true]);
    drop(store);

    // A database from before the column: nothing says where its reviews came from, so none of
    // them may pass for a review submitted in Bridge.
    rusqlite::Connection::open(&path)
        .expect("open raw")
        .execute_batch("ALTER TABLE reviews DROP COLUMN from_github_sync")
        .expect("drop column");
    let store = SqliteStore::open(&path).expect("migrate");
    assert_eq!(synced_flags(&store, &item.id).await, [true, true]);
    store
        .submit_review(review_input(
            &item.id,
            "neon-1",
            "sha-1",
            ReviewVerdict::Approved,
        ))
        .await
        .expect("review again");
    assert_eq!(synced_flags(&store, &item.id).await, [true, true, false]);
    drop(store);
    std::fs::remove_dir_all(&dir).expect("remove temp dir");
}

#[tokio::test]
async fn late_review_is_recorded_without_reopening_finished_work() {
    let store = SqliteStore::open_in_memory().expect("open store");

    for (pr_number, finished) in [(20, ItemStatus::Merged), (21, ItemStatus::Closed)] {
        let mut input = pr_item("Finished", "opus-1", "claude-opus-4-6", pr_number, "sha-1");
        input.status = Some(finished);
        // Only GitHub sync may record a PR as merged.
        input.from_github_sync = true;
        let item = store.create_item(input).await.expect("create item");

        for verdict in [ReviewVerdict::Approved, ReviewVerdict::ChangesRequested] {
            store
                .submit_review(review_input(&item.id, "neon-1", "sha-1", verdict))
                .await
                .expect("late review");
            let stored = store.get_item(&item.id).await.expect("get").expect("some");
            assert_eq!(stored.status, finished, "after {verdict:?}");
        }
        assert_eq!(
            store.list_reviews(&item.id).await.expect("reviews").len(),
            2
        );
    }
}

#[tokio::test]
async fn only_an_approval_submitted_in_bridge_takes_a_pr_off_the_review_queue() {
    let dir = std::env::temp_dir().join(format!("bridge-store-queue-{}", uuid::Uuid::new_v4()));
    let path = dir.join("bridge.db");
    let store = SqliteStore::open(&path).expect("open store");
    let queued = async |id: &str| {
        let filter = ReviewQueueFilter {
            project_slug: Some("penny".to_string()),
            reviewer_id: Some("neon-1".to_string()),
            reviewer_model: None,
            prefer_cross_model: false,
            limit: None,
        };
        let queue = store.review_queue(filter).await.expect("queue");
        queue.iter().any(|i| i.id == id)
    };

    // A task can track a PR too.
    for (kind, pr_number) in [(ItemKind::Pr, 40), (ItemKind::Task, 41)] {
        let mut input = pr_item("PR", "opus-1", "claude-opus-4-6", pr_number, "sha-1");
        input.kind = kind;
        input.status = Some(ItemStatus::InReview);
        let id = store.create_item(input).await.expect("create item").id;
        let review = |verdict, from_github_sync| {
            let mut review = review_input(&id, "neon-1", "sha-1", verdict);
            review.from_github_sync = from_github_sync;
            review
        };
        let approval = |from_github_sync| review(ReviewVerdict::Approved, from_github_sync);

        store.submit_review(approval(true)).await.expect("synced");
        let stored = store.get_item(&id).await.expect("get").expect("some");
        assert_eq!(stored.status, ItemStatus::Approved);
        assert!(queued(&id).await, "{kind:?}: synced approval");

        let comment = review(ReviewVerdict::Commented, true);
        store.submit_review(comment).await.expect("synced comment");
        assert!(queued(&id).await, "{kind:?}: synced comment");

        // Stored before Bridge recorded where reviews came from.
        rusqlite::Connection::open(&path)
            .expect("open raw")
            .execute("UPDATE reviews SET from_github_sync = NULL", [])
            .expect("clear origin");
        assert!(queued(&id).await, "{kind:?}: approval of unknown origin");

        store.submit_review(approval(false)).await.expect("bridge");
        assert!(!queued(&id).await, "{kind:?}: Bridge approval");
    }
    drop(store);
    std::fs::remove_dir_all(&dir).ok();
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

#[tokio::test]
async fn review_queue_includes_draft_in_progress_prs_orders_after_in_review_and_tracks_head_sha() {
    let store = SqliteStore::open_in_memory().expect("open store");

    // Draft PR (in_progress, P0) vs ready-for-review PR (in_review, P2).
    let mut draft_req = pr_item("Draft PR", "opus-1", "claude-opus-4-6", 201, "draft-sha-1");
    draft_req.status = Some(ItemStatus::InProgress);
    draft_req.priority = Priority::P0;
    let draft_pr = store.create_item(draft_req).await.expect("create draft pr");

    let mut ready_req = pr_item("Ready PR", "opus-1", "claude-opus-4-6", 202, "ready-sha-1");
    ready_req.status = Some(ItemStatus::InReview);
    ready_req.priority = Priority::P2;
    let ready_pr = store.create_item(ready_req).await.expect("create ready pr");

    // Non-PR in_progress task and blocked/merged/closed PRs must remain excluded.
    let mut in_prog_task = pr_item("WIP Task", "opus-1", "claude-opus-4-6", 203, "task-sha");
    in_prog_task.kind = ItemKind::Task;
    in_prog_task.pr_number = None;
    in_prog_task.status = Some(ItemStatus::InProgress);
    store
        .create_item(in_prog_task)
        .await
        .expect("create wip task");

    for (num, status) in [
        (204, ItemStatus::Blocked),
        (205, ItemStatus::Merged),
        (206, ItemStatus::Closed),
    ] {
        let mut excluded = pr_item("Excluded PR", "opus-1", "claude-opus-4-6", num, "excl-sha");
        excluded.status = Some(status);
        excluded.from_github_sync = true;
        store
            .create_item(excluded)
            .await
            .expect("create excluded pr");
    }

    // 1. Draft PR appears in queue, ordered AFTER in_review PR despite higher priority.
    let neon_filter = ReviewQueueFilter {
        project_slug: Some("penny".to_string()),
        reviewer_id: Some("neon-1".to_string()),
        reviewer_model: Some("gemini-3-pro".to_string()),
        prefer_cross_model: true,
        limit: None,
    };
    let q1 = store
        .review_queue(neon_filter.clone())
        .await
        .expect("initial queue");
    let q1_ids: Vec<&str> = q1.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(q1_ids, vec![ready_pr.id.as_str(), draft_pr.id.as_str()]);

    // Same-model reviewer with prefer_cross_model still skips Claude draft PR.
    let same_model = store
        .review_queue(ReviewQueueFilter {
            project_slug: Some("penny".to_string()),
            reviewer_id: Some("opus-2".to_string()),
            reviewer_model: Some("claude".to_string()),
            prefer_cross_model: true,
            limit: None,
        })
        .await
        .expect("same model queue");
    assert_eq!(same_model, Vec::<WorkItem>::new());

    // 2. Approving the draft PR at draft-sha-1 removes it from review_queue.
    store
        .submit_review(review_input(
            &draft_pr.id,
            "neon-1",
            "draft-sha-1",
            ReviewVerdict::Approved,
        ))
        .await
        .expect("approve draft pr");
    let q2 = store
        .review_queue(neon_filter.clone())
        .await
        .expect("queue after approval");
    assert_eq!(
        q2.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec![ready_pr.id.as_str()]
    );

    // 3. Advancing head_sha without manually resetting status makes the draft PR reappear.
    store
        .update_item(
            &draft_pr.id,
            UpdateItem {
                head_sha: Some("draft-sha-2".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("advance draft head_sha");
    let q3 = store
        .review_queue(neon_filter)
        .await
        .expect("queue after head_sha advance");
    assert!(q3.iter().any(|i| i.id == draft_pr.id));
    assert!(q3.iter().any(|i| i.id == ready_pr.id));
}
