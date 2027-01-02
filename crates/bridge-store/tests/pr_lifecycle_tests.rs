//! Native PR lifecycle state (`pr_state`) storage, backfill, AC auto-close, review-queue
//! exclusion, and immediate stale merge-approval cancellation tests.

#![allow(clippy::unwrap_used, clippy::too_many_lines)]

use bridge_core::{
    AcceptanceCriterion, AgentRole, ApprovalState, BridgeStore, ClaimItem, CreateApproval,
    CreateItem, HubEvent, ItemKind, ItemStatus, MessageSource, PostMessage, PrState, Priority,
    ReviewQueueFilter, ReviewVerdict, SYSTEM_AUTHOR_ID, SubmitReview, UpdateItem, UpsertProject,
    ac_open_on_merge_pr_external_ref,
};
use bridge_store::SqliteStore;
use rusqlite::Connection;
use uuid::Uuid;

fn demo_project() -> UpsertProject {
    UpsertProject {
        slug: "demo".to_string(),
        name: "Demo".to_string(),
        repo: Some("acme/demo".to_string()),
        default_branch: Some("main".to_string()),
        goal: None,
        codepaths: None,
        conventions: None,
        discord_channel_id: None,
        discord_webhook_url: None,
    }
}

fn ac(id: &str, text: &str, done: bool) -> AcceptanceCriterion {
    AcceptanceCriterion {
        id: id.to_string(),
        text: text.to_string(),
        done,
        proof: None,
    }
}

async fn setup_store() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    store.upsert_project(demo_project()).await.unwrap();
    store
}

#[tokio::test]
async fn startup_migration_backfills_pr_state_for_terminal_and_ac_open_on_merge_rows() {
    let db_path = std::env::temp_dir().join(format!("bridge-pr-lifecycle-{}.db", Uuid::new_v4()));

    // Seed a database via SqliteStore, then simulate legacy rows written before `pr_state`
    // existed by nulling out `pr_state` and setting stale `is_draft`/`has_conflicts`.
    {
        let store = SqliteStore::open(&db_path).unwrap();
        store.upsert_project(demo_project()).await.unwrap();

        let merged_pr = store
            .create_item(CreateItem {
                project_slug: "demo".to_string(),
                external_id: None,
                title: "Merged PR".to_string(),
                kind: ItemKind::Pr,
                status: Some(ItemStatus::Merged),
                priority: Priority::P2,
                description: String::new(),
                author_id: "opus-mac".to_string(),
                author_model: Some("claude-opus-4-6".to_string()),
                pr_number: Some(10),
                pr_url: None,
                branch: None,
                head_sha: None,
                checks_status: Some("green".to_string()),
                is_draft: false,
                is_fork: false,
                parent_id: None,
                blocked_by: Vec::new(),
                acceptance_criteria: Vec::new(),
                external_readonly: false,
                needs_human: false,
                milestone_id: None,
                from_github_sync: true,
                allow_checks_event: false,
            })
            .await
            .unwrap();

        let closed_pr = store
            .create_item(CreateItem {
                project_slug: "demo".to_string(),
                external_id: None,
                title: "Closed PR".to_string(),
                kind: ItemKind::Pr,
                status: Some(ItemStatus::Closed),
                priority: Priority::P2,
                description: String::new(),
                author_id: "opus-mac".to_string(),
                author_model: None,
                pr_number: Some(11),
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
                from_github_sync: true,
                allow_checks_event: false,
            })
            .await
            .unwrap();

        let open_for_acs = store
            .create_item(CreateItem {
                project_slug: "demo".to_string(),
                external_id: None,
                title: "Merged PR kept open for ACs".to_string(),
                kind: ItemKind::Task,
                status: Some(ItemStatus::Ready),
                priority: Priority::P1,
                description: String::new(),
                author_id: "opus-mac".to_string(),
                author_model: None,
                pr_number: Some(267),
                pr_url: None,
                branch: None,
                head_sha: Some("1354659e00000000000000000000000000000000".to_string()),
                checks_status: Some("green".to_string()),
                is_draft: false,
                is_fork: false,
                parent_id: None,
                blocked_by: Vec::new(),
                acceptance_criteria: vec![ac("ac-1", "Manual QA", false)],
                external_readonly: false,
                needs_human: false,
                milestone_id: None,
                from_github_sync: false,
                allow_checks_event: false,
            })
            .await
            .unwrap();

        store
            .post_message(PostMessage {
                project_slug: "demo".to_string(),
                channel: format!("item:{}", open_for_acs.id),
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_display: Some("Bridge".to_string()),
                author_role: Some(AgentRole::Agent),
                body: "[Open ACs Remaining] PR #267 merged".to_string(),
                mentions: Vec::new(),
                source: MessageSource::System,
                external_ref: Some(ac_open_on_merge_pr_external_ref(&open_for_acs.id, 267)),
            })
            .await
            .unwrap();

        // Simulate pre-migration state by clearing `pr_state` and injecting stale draft/conflicts.
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE work_items SET pr_state = NULL, is_draft = 1, has_conflicts = 1
             WHERE id IN (?1, ?2, ?3)",
            rusqlite::params![merged_pr.id, closed_pr.id, open_for_acs.id],
        )
        .unwrap();
    }

    // Reopening runs `init_schema`, which must idempotently backfill `pr_state`.
    let reopened = SqliteStore::open(&db_path).unwrap();
    let merged = reopened.find_item_by_pr("demo", 10).await.unwrap().unwrap();
    assert_eq!(merged.pr_state, Some(PrState::Merged));
    assert!(!merged.is_draft);

    let closed = reopened.find_item_by_pr("demo", 11).await.unwrap().unwrap();
    assert_eq!(closed.pr_state, Some(PrState::Closed));
    assert!(!closed.is_draft);

    let ac_item = reopened
        .find_item_by_pr("demo", 267)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ac_item.status, ItemStatus::Ready);
    assert_eq!(ac_item.pr_state, Some(PrState::Merged));
    assert!(!ac_item.is_draft);
    assert_eq!(ac_item.has_conflicts, Some(false));

    drop(reopened);
    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_file(format!("{}-wal", db_path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", db_path.display()));
}

#[tokio::test]
async fn checking_final_ac_after_pr_merge_auto_closes_task_clears_lease_and_wakes_dependents() {
    let store = setup_store().await;
    let task = store
        .create_item(CreateItem {
            project_slug: "demo".to_string(),
            external_id: None,
            title: "Task awaiting final AC".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::InProgress),
            priority: Priority::P1,
            description: String::new(),
            author_id: "opus-mac".to_string(),
            author_model: None,
            pr_number: Some(267),
            pr_url: None,
            branch: None,
            head_sha: Some("1354659e00000000000000000000000000000000".to_string()),
            checks_status: Some("green".to_string()),
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: vec![
                ac("ac-1", "Code merged", true),
                ac("ac-2", "Verify on device", false),
            ],
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .unwrap();
    store
        .claim_item(ClaimItem {
            item_id: task.id.clone(),
            agent_id: "opus-mac".to_string(),
            lease_secs: Some(600),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .unwrap();

    let dependent = store
        .create_item(CreateItem {
            project_slug: "demo".to_string(),
            external_id: None,
            title: "Downstream task".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Blocked),
            priority: Priority::P1,
            description: String::new(),
            author_id: "neon-mac".to_string(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: vec![task.id.clone()],
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .unwrap();

    // GitHub sync records that PR #267 merged while keeping the task open for AC #2.
    let synced = store
        .update_item(
            &task.id,
            UpdateItem {
                pr_state: Some(PrState::Merged),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(synced.pr_state, Some(PrState::Merged));
    assert_eq!(synced.status, ItemStatus::InProgress);

    // Checking off the final acceptance criterion auto-closes the task immediately!
    let completed = store
        .update_item(
            &task.id,
            UpdateItem {
                acceptance_criteria: Some(vec![
                    ac("ac-1", "Code merged", true),
                    ac("ac-2", "Verify on device", true),
                ]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(completed.status, ItemStatus::Merged);
    assert!(completed.assignee_id.is_none());
    assert!(completed.lease_expires_at.is_none());

    let dep_after = store.get_item(&dependent.id).await.unwrap().unwrap();
    assert_eq!(dep_after.status, ItemStatus::Ready);
}

#[tokio::test]
async fn terminal_pr_state_cancels_stale_merge_approvals_excludes_review_queue_and_guards_forgeries()
 {
    let store = setup_store().await;
    let mut events = store.subscribe();

    let task = store
        .create_item(CreateItem {
            project_slug: "demo".to_string(),
            external_id: None,
            title: "Open PR task".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::InReview),
            priority: Priority::P1,
            description: String::new(),
            author_id: "opus-mac".to_string(),
            author_model: Some("claude-opus-4-6".to_string()),
            pr_number: Some(42),
            pr_url: None,
            branch: None,
            head_sha: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
            checks_status: Some("green".to_string()),
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: vec![ac("ac-1", "Check on iOS", false)],
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .unwrap();

    // Forged manual pr_state = Merged without from_github_sync is rejected.
    assert!(
        store
            .update_item(
                &task.id,
                UpdateItem {
                    pr_state: Some(PrState::Merged),
                    from_github_sync: false,
                    ..Default::default()
                },
            )
            .await
            .is_err()
    );

    // Raise a pending merge_pr approval card for PR #42.
    let card = store
        .create_approval(CreateApproval {
            project_slug: "demo".to_string(),
            channel: "general".to_string(),
            requester_id: "opus-mac".to_string(),
            requester_role: Some(AgentRole::Agent),
            kind: bridge_core::ApprovalKind::Approval,
            action_kind: "merge_pr".to_string(),
            title: "Merge PR #42".to_string(),
            target: "acme/demo PR #42 @ aaaaaaaaaaaa".to_string(),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: "Ready to merge".to_string(),
            options: Vec::new(),
            ttl_secs: Some(3600),
            post_message: false,
            source: MessageSource::Mcp,
            session_run_id: None,
        })
        .await
        .unwrap();

    // PR #42 currently appears in the review queue.
    let queue_before = store
        .review_queue(ReviewQueueFilter {
            project_slug: Some("demo".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(queue_before.len(), 1);

    // GitHub sync marks pr_state = Merged while keeping status = InReview (or Ready) for ACs.
    let updated = store
        .update_item(
            &task.id,
            UpdateItem {
                pr_state: Some(PrState::Merged),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.pr_state, Some(PrState::Merged));

    // 1. Stale merge approval card is IMMEDIATELY auto-cancelled and broadcast!
    let card_after = store.get_approval(&card.id).await.unwrap().unwrap();
    assert_eq!(card_after.state, ApprovalState::Cancelled);
    let mut saw_approval_cancel = false;
    while let Ok(evt) = events.try_recv() {
        if let HubEvent::ApprovalUpdated(a) = evt
            && a.id == card.id
            && a.state == ApprovalState::Cancelled
        {
            saw_approval_cancel = true;
        }
    }
    assert!(
        saw_approval_cancel,
        "expected HubEvent::ApprovalUpdated for auto-cancelled card"
    );

    // 2. review_queue excludes items with terminal pr_state even if status is InReview.
    let queue_after = store
        .review_queue(ReviewQueueFilter {
            project_slug: Some("demo".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(queue_after.len(), 0);

    // 3. A late review arriving after pr_state = Merged is recorded without flipping item status.
    store
        .submit_review(SubmitReview {
            item_id: task.id.clone(),
            reviewer_id: "neon-mac".to_string(),
            reviewer_model: Some("gemini-3-pro".to_string()),
            head_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            verdict: ReviewVerdict::ChangesRequested,
            summary: "Late note".to_string(),
            findings: Vec::new(),
            github_comment_url: None,
            from_github_sync: true,
        })
        .await
        .unwrap();
    let after_late_review = store.get_item(&task.id).await.unwrap().unwrap();
    assert_eq!(after_late_review.status, ItemStatus::InReview);

    // 4. Switching to a new follow-up PR resets pr_state to Open, and forging status = Merged on
    //    that new PR is rejected.
    assert!(
        store
            .update_item(
                &task.id,
                UpdateItem {
                    pr_number: Some(43),
                    status: Some(ItemStatus::Merged),
                    from_github_sync: false,
                    ..Default::default()
                },
            )
            .await
            .is_err()
    );
    let moved_pr = store
        .update_item(
            &task.id,
            UpdateItem {
                pr_number: Some(43),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(moved_pr.pr_state, Some(PrState::Open));
}
