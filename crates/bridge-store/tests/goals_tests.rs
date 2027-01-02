//! Goals, many-to-many `goal_links`, and append-only `goal_evidence` invariants.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::assert_is_empty,
    clippy::too_many_lines
)]

use bridge_core::{
    AddGoalLink, AgentRole, BridgeError, BridgeStore, ChatSearchQuery, CreateAttachment,
    CreateGoal, CreateItem, CreateMilestone, CreateThread, CreateVerificationRun, ForumThread,
    GoalCheckinCadence, GoalChecklistItem, GoalDirection, GoalEvidenceSource, GoalFilter, GoalKind,
    GoalLinkKind, GoalStatus, HubEvent, ItemKind, ItemStatus, MessageSource, PostMessage, Priority,
    RecordGoalEvidence, SearchScope, THREAD_CATEGORY_GOALS, THREAD_TAG_GOAL_DRAFT, UpdateGoal,
    UpdateGoalAutonomy, UpdateVerificationRun, UpsertProject, VerificationState, thread_channel,
};
use bridge_store::SqliteStore;

async fn setup_store() -> SqliteStore {
    let store = SqliteStore::open_in_memory().expect("open store");
    for slug in ["bridge", "other"] {
        store
            .upsert_project(UpsertProject {
                slug: slug.to_string(),
                name: slug.to_string(),
                repo: None,
                default_branch: Some("main".to_string()),
                goal: Some(String::new()),
                codepaths: Some(Vec::new()),
                conventions: Some(String::new()),
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .expect("create project");
    }
    store
}

const SHA_A: &str = "1111111111111111111111111111111111111111";
const SHA_B: &str = "2222222222222222222222222222222222222222";

#[tokio::test]
async fn only_hub_measured_evidence_advances_current_value_and_requires_passing_run() {
    let store = setup_store().await;
    let mut rx = store.subscribe();

    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Make Bridge MCP 100x faster".to_string(),
            statement: "Cut p95 latency without dropping durability".to_string(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: Some("p95 tool latency".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("mcp_bench".to_string()),
            baseline_value: None, // seeded by first hub_measured run!
            target_value: Some(4.2),
            checklist: Vec::new(),
            daily_turn_budget: Some(12),
            checkin_cadence: Some(GoalCheckinCadence::Every6h),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "zane".to_string(),
        })
        .await
        .expect("create goal");

    assert_eq!(goal.current_value, None);
    assert_eq!(goal.progress_pct, None);

    // 1. Hypothesis NEVER moves current_value or baseline_value.
    let (hyp, after_hyp) = store
        .record_goal_evidence(RecordGoalEvidence {
            goal_id: goal.id.clone(),
            source: GoalEvidenceSource::Hypothesis,
            value: Some(20.0),
            verification_run_id: None,
            commit_sha: Some(SHA_A.to_string()),
            attachment_id: None,
            summary: "Local branch estimate".to_string(),
            recorded_by: "neon-mac".to_string(),
        })
        .await
        .expect("record hypothesis");
    assert_eq!(hyp.source, GoalEvidenceSource::Hypothesis);
    assert_eq!(after_hyp.baseline_value, None);
    assert_eq!(after_hyp.current_value, None);

    // 2. hub_measured rejects missing verification_run_id.
    assert!(matches!(
        store
            .record_goal_evidence(RecordGoalEvidence {
                goal_id: goal.id.clone(),
                source: GoalEvidenceSource::HubMeasured,
                value: Some(420.0),
                verification_run_id: None,
                commit_sha: None,
                attachment_id: None,
                summary: "Spoofed".to_string(),
                recorded_by: "zane".to_string(),
            })
            .await,
        Err(BridgeError::InvalidInput(_))
    ));

    // 3. Create queued (non-passed), wrong-suite, wrong-project, and valid passing runs.
    let queued_run = store
        .create_verification_run(CreateVerificationRun {
            project_slug: "bridge".to_string(),
            sha: SHA_A.to_string(),
            suite: "mcp_bench".to_string(),
            command: vec!["true".to_string()],
            required: false,
            requested_by: "zane".to_string(),
        })
        .await
        .expect("queued run");
    assert!(matches!(
        store
            .record_goal_evidence(RecordGoalEvidence {
                goal_id: goal.id.clone(),
                source: GoalEvidenceSource::HubMeasured,
                value: Some(420.0),
                verification_run_id: Some(queued_run.id.clone()),
                commit_sha: None,
                attachment_id: None,
                summary: "Not passed yet".to_string(),
                recorded_by: "zane".to_string(),
            })
            .await,
        Err(BridgeError::InvalidInput(_))
    ));

    let wrong_suite = store
        .create_verification_run(CreateVerificationRun {
            project_slug: "bridge".to_string(),
            sha: SHA_A.to_string(),
            suite: "other_suite".to_string(),
            command: vec!["true".to_string()],
            required: false,
            requested_by: "zane".to_string(),
        })
        .await
        .expect("wrong suite run");
    store
        .update_verification_run(
            &wrong_suite.id,
            UpdateVerificationRun {
                state: VerificationState::Passed,
                exit_code: Some(0),
                duration_ms: Some(10),
                log_tail: None,
            },
        )
        .await
        .expect("pass wrong suite");
    assert!(matches!(
        store
            .record_goal_evidence(RecordGoalEvidence {
                goal_id: goal.id.clone(),
                source: GoalEvidenceSource::HubMeasured,
                value: Some(420.0),
                verification_run_id: Some(wrong_suite.id),
                commit_sha: None,
                attachment_id: None,
                summary: "Wrong suite".to_string(),
                recorded_by: "zane".to_string(),
            })
            .await,
        Err(BridgeError::InvalidInput(_))
    ));

    let other_proj_run = store
        .create_verification_run(CreateVerificationRun {
            project_slug: "other".to_string(),
            sha: SHA_A.to_string(),
            suite: "mcp_bench".to_string(),
            command: vec!["true".to_string()],
            required: false,
            requested_by: "zane".to_string(),
        })
        .await
        .expect("other project run");
    store
        .update_verification_run(
            &other_proj_run.id,
            UpdateVerificationRun {
                state: VerificationState::Passed,
                exit_code: Some(0),
                duration_ms: Some(10),
                log_tail: None,
            },
        )
        .await
        .expect("pass other project");
    assert!(matches!(
        store
            .record_goal_evidence(RecordGoalEvidence {
                goal_id: goal.id.clone(),
                source: GoalEvidenceSource::HubMeasured,
                value: Some(420.0),
                verification_run_id: Some(other_proj_run.id),
                commit_sha: None,
                attachment_id: None,
                summary: "Cross project".to_string(),
                recorded_by: "zane".to_string(),
            })
            .await,
        Err(BridgeError::InvalidInput(_))
    ));

    // Pass queued_run -> valid baseline measurement (420 ms).
    store
        .update_verification_run(
            &queued_run.id,
            UpdateVerificationRun {
                state: VerificationState::Passed,
                exit_code: Some(0),
                duration_ms: Some(500),
                log_tail: Some("p95=420".to_string()),
            },
        )
        .await
        .expect("pass baseline run");

    // Mismatched SHA rejected.
    assert!(matches!(
        store
            .record_goal_evidence(RecordGoalEvidence {
                goal_id: goal.id.clone(),
                source: GoalEvidenceSource::HubMeasured,
                value: Some(420.0),
                verification_run_id: Some(queued_run.id.clone()),
                commit_sha: Some(SHA_B.to_string()),
                attachment_id: None,
                summary: "Wrong SHA".to_string(),
                recorded_by: "zane".to_string(),
            })
            .await,
        Err(BridgeError::InvalidInput(_))
    ));

    // Cross-project attachment rejected.
    let other_att = store
        .create_attachment(CreateAttachment {
            project_slug: "other".to_string(),
            uploader_id: "zane".to_string(),
            filename: "bench.json".to_string(),
            content_type: "application/json".to_string(),
            data: b"{}".to_vec(),
        })
        .await
        .expect("other attachment");
    assert!(matches!(
        store
            .record_goal_evidence(RecordGoalEvidence {
                goal_id: goal.id.clone(),
                source: GoalEvidenceSource::HubMeasured,
                value: Some(420.0),
                verification_run_id: Some(queued_run.id.clone()),
                commit_sha: None,
                attachment_id: Some(other_att.id),
                summary: "Wrong attachment project".to_string(),
                recorded_by: "zane".to_string(),
            })
            .await,
        Err(BridgeError::InvalidInput(_))
    ));

    // Valid baseline auto-populates commit_sha from run and seeds baseline_value.
    let (ev_b0, g_b0) = store
        .record_goal_evidence(RecordGoalEvidence {
            goal_id: goal.id.clone(),
            source: GoalEvidenceSource::HubMeasured,
            value: Some(420.0),
            verification_run_id: Some(queued_run.id.clone()),
            commit_sha: None,
            attachment_id: None,
            summary: "Baseline on main".to_string(),
            recorded_by: "zane".to_string(),
        })
        .await
        .expect("record baseline");
    assert_eq!(ev_b0.commit_sha.as_deref(), Some(SHA_A));
    assert_eq!(g_b0.baseline_value, Some(420.0));
    assert_eq!(g_b0.current_value, Some(420.0));
    assert_eq!(g_b0.progress_pct, Some(0));
    assert!(g_b0.uses_log_scale);

    // Second passing run at 68 ms -> honest log-scale 40%.
    let run_c4 = store
        .create_verification_run(CreateVerificationRun {
            project_slug: "bridge".to_string(),
            sha: SHA_B.to_string(),
            suite: "mcp_bench".to_string(),
            command: vec!["true".to_string()],
            required: false,
            requested_by: "zane".to_string(),
        })
        .await
        .expect("run c4");
    store
        .update_verification_run(
            &run_c4.id,
            UpdateVerificationRun {
                state: VerificationState::Passed,
                exit_code: Some(0),
                duration_ms: Some(400),
                log_tail: Some("p95=68".to_string()),
            },
        )
        .await
        .expect("pass c4");
    let (_, after_c4) = store
        .record_goal_evidence(RecordGoalEvidence {
            goal_id: goal.id.clone(),
            source: GoalEvidenceSource::HubMeasured,
            value: Some(68.0),
            verification_run_id: Some(run_c4.id),
            commit_sha: Some(SHA_B.to_string()),
            attachment_id: None,
            summary: "WAL read pool".to_string(),
            recorded_by: "zane".to_string(),
        })
        .await
        .expect("record c4");
    assert_eq!(after_c4.baseline_value, Some(420.0));
    assert_eq!(after_c4.current_value, Some(68.0));
    assert_eq!(after_c4.progress_pct, Some(40));
    assert!(after_c4.uses_log_scale);
    // Target check doesn't silently flip status to Met — human sign-off required.
    assert_eq!(after_c4.status, GoalStatus::Active);

    // UpdateGoal never overwrites current_value.
    let updated = store
        .update_goal(
            &goal.id,
            UpdateGoal {
                title: Some("Make Bridge MCP 100× faster".to_string()),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await
        .expect("update goal");
    assert_eq!(updated.current_value, Some(68.0));

    // Append-only evidence filtering works.
    let all = store.list_goal_evidence(&goal.id, None, 50).await.unwrap();
    assert_eq!(all.len(), 3);
    let measured = store
        .list_goal_evidence(&goal.id, Some(GoalEvidenceSource::HubMeasured), 50)
        .await
        .unwrap();
    assert_eq!(measured.len(), 2);
    let hyps = store
        .list_goal_evidence(&goal.id, Some(GoalEvidenceSource::Hypothesis), 50)
        .await
        .unwrap();
    assert_eq!(hyps.len(), 1);

    // Confirm GoalEvidenceRecorded and GoalUpdated SSE events arrived.
    let mut saw_ev = false;
    let mut saw_updated = false;
    while let Ok(evt) = rx.try_recv() {
        match evt {
            HubEvent::GoalEvidenceRecorded { goal_id, .. } if goal_id == goal.id => saw_ev = true,
            HubEvent::GoalUpdated { goal_id, .. } if goal_id == goal.id => saw_updated = true,
            _ => {}
        }
    }
    assert!(saw_ev && saw_updated);
}

#[tokio::test]
async fn goal_links_enforce_same_project_and_are_idempotent() {
    let store = setup_store().await;
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Ship goals".to_string(),
            statement: String::new(),
            kind: GoalKind::Checklist,
            status: None,
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "s1".to_string(),
                text: "Design".to_string(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: None,
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "neon-mac".to_string(),
        })
        .await
        .expect("create goal");

    let ms = store
        .create_milestone(CreateMilestone {
            project_slug: "bridge".to_string(),
            title: "v0.8.0".to_string(),
            description: String::new(),
            status: None,
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "zane".to_string(),
        })
        .await
        .expect("milestone");
    let item = store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Task".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Ready),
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
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .expect("item");
    let thread = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Check-in".to_string(),
            category: Some("architecture".to_string()),
            body: "Round 1".to_string(),
            author_id: "zane".to_string(),
            author_model: None,
            tags: Vec::new(),
            pinned: false,
        })
        .await
        .expect("thread");
    let other_item = store
        .create_item(CreateItem {
            project_slug: "other".to_string(),
            external_id: None,
            title: "Wrong project".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Ready),
            priority: Priority::P2,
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
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .expect("other item");

    // Cross-project link rejected.
    assert!(matches!(
        store
            .add_goal_link(AddGoalLink {
                goal_id: goal.id.clone(),
                target_kind: GoalLinkKind::Item,
                target_id: other_item.id,
                created_by: "neon-mac".to_string(),
            })
            .await,
        Err(BridgeError::InvalidInput(_))
    ));

    // Same-project links succeed and are idempotent.
    for (kind, tid) in [
        (GoalLinkKind::Milestone, ms.id.as_str()),
        (GoalLinkKind::Item, item.id.as_str()),
        (GoalLinkKind::Thread, thread.id.as_str()),
        (GoalLinkKind::Item, item.id.as_str()),
    ] {
        store
            .add_goal_link(AddGoalLink {
                goal_id: goal.id.clone(),
                target_kind: kind,
                target_id: tid.to_string(),
                created_by: "neon-mac".to_string(),
            })
            .await
            .expect("add link");
    }

    let fetched = store.get_goal(&goal.id).await.unwrap().unwrap();
    assert_eq!(fetched.links.len(), 3);

    // Checklist tick emits an automatic audit evidence row.
    let ticked = store
        .update_goal(
            &goal.id,
            UpdateGoal {
                checklist: Some(vec![GoalChecklistItem {
                    id: "s1".to_string(),
                    text: "Design".to_string(),
                    done: true,
                    proof: Some("1067ecab".to_string()),
                }]),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await
        .expect("tick checklist");
    assert_eq!(ticked.progress_pct, Some(100));
    let ev = store
        .list_goal_evidence(&goal.id, Some(GoalEvidenceSource::Checklist), 10)
        .await
        .unwrap();
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].recorded_by, "zane");

    // Removing a link and deleting the goal cascades cleanly.
    let (_, removed) = store
        .remove_goal_link(&goal.id, GoalLinkKind::Item, &item.id)
        .await
        .expect("remove link");
    assert!(removed);
    let listed = store
        .list_goals(GoalFilter {
            project_slug: "bridge".to_string(),
            status: Some(GoalStatus::Draft),
        })
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].links.len(), 2);

    store.delete_goal(&goal.id).await.expect("delete goal");
    assert!(store.get_goal(&goal.id).await.unwrap().is_none());
    assert_eq!(
        store
            .list_goal_evidence(&goal.id, None, 10)
            .await
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn first_measurement_past_target_does_not_lock_goal_and_delete_milestone_clears_links() {
    let store = setup_store().await;
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Sub-10ms".to_string(),
            statement: "Keep p95 under 10ms".to_string(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: Some("p95".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".to_string()),
            baseline_value: None,
            target_value: Some(10.0),
            checklist: Vec::new(),
            daily_turn_budget: None,
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "zane".to_string(),
        })
        .await
        .expect("create goal");

    let run = store
        .create_verification_run(CreateVerificationRun {
            project_slug: "bridge".to_string(),
            sha: SHA_A.to_string(),
            suite: "bench".to_string(),
            command: vec!["true".to_string()],
            required: false,
            requested_by: "zane".to_string(),
        })
        .await
        .expect("create run");
    store
        .update_verification_run(
            &run.id,
            UpdateVerificationRun {
                state: VerificationState::Passed,
                exit_code: Some(0),
                duration_ms: Some(10),
                log_tail: None,
            },
        )
        .await
        .expect("pass run");

    let (_, after) = store
        .record_goal_evidence(RecordGoalEvidence {
            goal_id: goal.id.clone(),
            source: GoalEvidenceSource::HubMeasured,
            value: Some(8.0),
            verification_run_id: Some(run.id),
            commit_sha: None,
            attachment_id: None,
            summary: "Already beats target".to_string(),
            recorded_by: "zane".to_string(),
        })
        .await
        .expect("record past target");
    assert_eq!(after.baseline_value, None);
    assert_eq!(after.current_value, Some(8.0));
    assert_eq!(after.progress_pct, Some(100));

    // Non-admin cannot rewrite active goal atomically in store, while admin can pause/met/archive.
    assert!(matches!(
        store
            .update_goal(
                &goal.id,
                UpdateGoal {
                    statement: Some("Tampered".to_string()),
                    ..Default::default()
                },
                "neon-mac",
                false,
            )
            .await,
        Err(BridgeError::Forbidden)
    ));
    let met = store
        .update_goal(
            &goal.id,
            UpdateGoal {
                status: Some(GoalStatus::Met),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await
        .expect("admin can mark met");
    assert_eq!(met.status, GoalStatus::Met);

    // Deleting a linked milestone removes its dangling goal_links row.
    let ms = store
        .create_milestone(CreateMilestone {
            project_slug: "bridge".to_string(),
            title: "m1".to_string(),
            description: String::new(),
            status: None,
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "zane".to_string(),
        })
        .await
        .expect("create milestone");
    store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Milestone,
            target_id: ms.id.clone(),
            created_by: "zane".to_string(),
        })
        .await
        .expect("link milestone");
    assert_eq!(
        store.get_goal(&goal.id).await.unwrap().unwrap().links.len(),
        1
    );
    store
        .delete_milestone(&ms.id)
        .await
        .expect("delete milestone");
    assert_eq!(
        store.get_goal(&goal.id).await.unwrap().unwrap().links.len(),
        0
    );

    // Removing a ticked checklist item records an audit row.
    let chk_goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Checklist".to_string(),
            statement: String::new(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "done-1".to_string(),
                text: "Shipped".to_string(),
                done: true,
                proof: None,
            }],
            daily_turn_budget: None,
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "zane".to_string(),
        })
        .await
        .expect("create checklist goal");
    store
        .update_goal(
            &chk_goal.id,
            UpdateGoal {
                checklist: Some(Vec::new()),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await
        .expect("remove ticked item");
    assert_eq!(
        store
            .list_goal_evidence(&chk_goal.id, Some(GoalEvidenceSource::Checklist), 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn draft_checklist_blocks_non_admin_tampering_and_allows_unticked_edits() {
    let store = setup_store().await;
    let item_a = GoalChecklistItem {
        id: "a".to_string(),
        text: "Admin ticked".to_string(),
        done: true,
        proof: Some("abc123".to_string()),
    };
    let item_b = GoalChecklistItem {
        id: "b".to_string(),
        text: "Open step".to_string(),
        done: false,
        proof: None,
    };
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Draft checklist".to_string(),
            statement: String::new(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Draft),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![item_a.clone(), item_b.clone()],
            daily_turn_budget: None,
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "zane".to_string(),
        })
        .await
        .expect("create draft checklist goal");
    assert_eq!(goal.progress_pct, Some(50));

    // Unticking, removing, or editing item_a as a non-admin is rejected without changing state or recording audit rows.
    for bad_list in [
        vec![
            GoalChecklistItem {
                done: false,
                ..item_a.clone()
            },
            item_b.clone(),
        ],
        vec![item_b.clone()],
        vec![
            GoalChecklistItem {
                text: "Changed".to_string(),
                ..item_a.clone()
            },
            item_b.clone(),
        ],
        vec![
            GoalChecklistItem {
                proof: Some("tampered".to_string()),
                ..item_a.clone()
            },
            item_b.clone(),
        ],
    ] {
        let err = store
            .update_goal(
                &goal.id,
                UpdateGoal {
                    checklist: Some(bad_list),
                    ..Default::default()
                },
                "agent",
                false,
            )
            .await
            .expect_err("non-admin must not alter admin-ticked draft item");
        assert!(matches!(err, BridgeError::Forbidden));
    }

    let unchanged = store.get_goal(&goal.id).await.unwrap().unwrap();
    assert_eq!(unchanged.progress_pct, Some(50));
    assert_eq!(unchanged.checklist, vec![item_a.clone(), item_b.clone()]);
    assert!(
        store
            .list_goal_evidence(&goal.id, Some(GoalEvidenceSource::Checklist), 10)
            .await
            .unwrap()
            .is_empty()
    );

    // Editing item_b while keeping item_a unchanged succeeds and emits no checklist audit row.
    let updated = store
        .update_goal(
            &goal.id,
            UpdateGoal {
                checklist: Some(vec![
                    item_a.clone(),
                    GoalChecklistItem {
                        text: "Refined open step".to_string(),
                        ..item_b
                    },
                ]),
                ..Default::default()
            },
            "agent",
            false,
        )
        .await
        .expect("non-admin can edit unticked items while preserving ticked item");
    assert_eq!(updated.progress_pct, Some(50));
    assert_eq!(updated.checklist[0], item_a);
    assert_eq!(updated.checklist[1].text, "Refined open step");
    assert!(
        store
            .list_goal_evidence(&goal.id, Some(GoalEvidenceSource::Checklist), 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn goal_pr_hold_is_permanent_and_follows_tasks_and_prs() {
    let store = setup_store().await;
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Held".to_string(),
            statement: String::new(),
            kind: GoalKind::Checklist,
            status: None,
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: Vec::new(),
            daily_turn_budget: None,
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "zane".to_string(),
        })
        .await
        .expect("create goal");
    let new_item = |pr_number: Option<u64>, parent_id: Option<String>| CreateItem {
        project_slug: "bridge".to_string(),
        external_id: None,
        title: "Work".to_string(),
        kind: ItemKind::Task,
        status: Some(ItemStatus::Ready),
        priority: Priority::P1,
        description: String::new(),
        author_id: "neon-mac".to_string(),
        author_model: None,
        pr_number,
        pr_url: None,
        branch: None,
        head_sha: None,
        checks_status: None,
        is_draft: false,
        is_fork: false,
        parent_id,
        blocked_by: Vec::new(),
        acceptance_criteria: Vec::new(),
        external_readonly: false,
        milestone_id: None,
        from_github_sync: false,
        allow_checks_event: false,
    };

    // The PR is attached before its task joins the goal.
    let task = store.create_item(new_item(Some(1), None)).await.unwrap();
    store.create_item(new_item(Some(2), None)).await.unwrap();
    assert_eq!(store.goal_holding_pr("bridge", 1).await.unwrap(), None);
    store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: task.id.clone(),
            created_by: "zane".to_string(),
        })
        .await
        .unwrap();
    let held = Some(goal.id.clone());
    assert_eq!(store.goal_holding_pr("bridge", 1).await.unwrap(), held);

    // Subtasks created later are held, and so are PRs merely opened for them.
    let child = store
        .create_item(new_item(None, Some(task.id.clone())))
        .await
        .unwrap();
    store
        .record_pr_task_refs("bridge", 3, &[child.id[..8].to_uppercase()])
        .await
        .unwrap();
    assert_eq!(store.goal_holding_pr("bridge", 3).await.unwrap(), held);

    // A ref too short to name an item ties the PR to nothing.
    store
        .record_pr_task_refs("bridge", 5, &[String::new(), child.id[..7].to_string()])
        .await
        .unwrap();
    assert_eq!(store.goal_holding_pr("bridge", 5).await.unwrap(), None);

    // Moving the PR number off the held task does not free the PR.
    store
        .update_item(
            &task.id,
            bridge_core::UpdateItem {
                pr_number: Some(4),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(store.goal_holding_pr("bridge", 1).await.unwrap(), held);
    assert_eq!(store.goal_holding_pr("bridge", 4).await.unwrap(), held);

    // Deleting the goal does not lift the hold either.
    store.delete_goal(&goal.id).await.unwrap();
    assert_eq!(store.goal_holding_pr("bridge", 1).await.unwrap(), held);

    assert_eq!(store.goal_holding_pr("bridge", 2).await.unwrap(), None);
    assert_eq!(store.goal_holding_pr("other", 1).await.unwrap(), None);
}

#[tokio::test]
async fn goal_autonomy_applies_to_its_scopes_and_one_strict_goal_wins() {
    let store = setup_store().await;
    let checklist_goal = |title: &str| CreateGoal {
        project_slug: "bridge".to_string(),
        title: title.to_string(),
        statement: String::new(),
        kind: GoalKind::Checklist,
        status: None,
        metric_name: None,
        metric_unit: None,
        direction: None,
        verify_suite: None,
        baseline_value: None,
        target_value: None,
        checklist: Vec::new(),
        daily_turn_budget: None,
        checkin_cadence: None,
        stop_after_flat_checkins: None,
        thread_id: None,
        created_by: "zane".to_string(),
    };
    let open = store.create_goal(checklist_goal("Open")).await.unwrap();
    let strict = store.create_goal(checklist_goal("Strict")).await.unwrap();
    assert!(open.autonomy.agent_edits && !open.autonomy.auto_merge);

    let new_item = |kind: ItemKind, pr_number: u64| CreateItem {
        project_slug: "bridge".to_string(),
        external_id: None,
        title: "Shared".to_string(),
        kind,
        status: Some(ItemStatus::Ready),
        priority: Priority::P1,
        description: String::new(),
        author_id: "neon-mac".to_string(),
        author_model: None,
        pr_number: Some(pr_number),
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
        milestone_id: None,
        from_github_sync: false,
        allow_checks_event: false,
    };
    let task = store
        .create_item(new_item(ItemKind::Task, 9))
        .await
        .unwrap();
    // PR 11 has its own item and only names the task, so nothing links that item to the goal.
    let pr_item = store.create_item(new_item(ItemKind::Pr, 11)).await.unwrap();
    store
        .record_pr_task_refs("bridge", 11, std::slice::from_ref(&task.id))
        .await
        .unwrap();
    let unrelated = store.create_item(new_item(ItemKind::Pr, 12)).await.unwrap();
    let new_thread = |title: &str| CreateThread {
        project_slug: "bridge".to_string(),
        title: title.to_string(),
        category: None,
        body: String::new(),
        author_id: "zane".to_string(),
        author_model: None,
        tags: Vec::new(),
        pinned: false,
    };
    let thread = store.create_thread(new_thread("Plan")).await.unwrap();
    let own_thread = store.create_thread(new_thread("Check-ins")).await.unwrap();
    let set_own_thread = |patch: UpdateGoal| store.update_goal(&strict.id, patch, "agent", false);
    set_own_thread(UpdateGoal {
        thread_id: Some(own_thread.id.clone()),
        ..Default::default()
    })
    .await
    .unwrap();
    for (goal, kind, target) in [
        (&open, GoalLinkKind::Item, &task.id),
        (&strict, GoalLinkKind::Item, &task.id),
        (&strict, GoalLinkKind::Thread, &thread.id),
    ] {
        store
            .add_goal_link(AddGoalLink {
                goal_id: goal.id.clone(),
                target_kind: kind,
                target_id: target.clone(),
                created_by: "zane".to_string(),
            })
            .await
            .unwrap();
    }

    let scopes = [
        format!("item:{}", task.id),
        "pr:9".to_string(),
        format!("item:{}", pr_item.id),
        "pr:11".to_string(),
        format!("thread:{}", thread.id),
        format!("thread:{}", own_thread.id),
    ];
    let allows = |scope: String| {
        let store = &store;
        async move {
            store
                .goal_scope_allows_agent_edits("bridge", &scope)
                .await
                .unwrap()
        }
    };
    for scope in &scopes {
        assert!(allows(scope.clone()).await, "{scope}");
    }

    let set = |goal_id: String, patch: UpdateGoalAutonomy| {
        let store = &store;
        async move { store.set_goal_autonomy(&goal_id, patch).await.unwrap() }
    };
    let updated = set(
        strict.id.clone(),
        UpdateGoalAutonomy {
            agent_edits: Some(false),
            auto_merge: None,
        },
    )
    .await;
    assert!(!updated.autonomy.agent_edits && !updated.autonomy.auto_merge);
    for scope in &scopes {
        assert!(!allows(scope.clone()).await, "{scope}");
    }
    assert!(allows("channel:general".to_string()).await);
    assert!(allows("pr:10".to_string()).await);
    assert!(allows(format!("item:{}", unrelated.id)).await);

    // An agent can unlink the goal's work, but that does not lift the setting.
    for (kind, target) in [
        (GoalLinkKind::Item, &task.id),
        (GoalLinkKind::Thread, &thread.id),
    ] {
        store
            .remove_goal_link(&strict.id, kind, target)
            .await
            .unwrap();
    }
    set_own_thread(UpdateGoal {
        clear_thread_id: true,
        ..Default::default()
    })
    .await
    .unwrap();
    for scope in &scopes {
        assert!(!allows(scope.clone()).await, "{scope} after unlinking");
    }

    // Auto-merge needs every goal behind the PR to opt in.
    let opt_in = UpdateGoalAutonomy {
        agent_edits: None,
        auto_merge: Some(true),
    };
    set(open.id.clone(), opt_in).await;
    assert_eq!(
        store.goal_holding_pr("bridge", 9).await.unwrap(),
        Some(strict.id.clone())
    );
    set(strict.id.clone(), opt_in).await;
    assert_eq!(store.goal_holding_pr("bridge", 9).await.unwrap(), None);
}

#[tokio::test]
async fn search_chat_excludes_goal_draft_threads_and_replies_across_fts_fuzzy_and_seq() {
    let store = setup_store().await;
    let draft_thread = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Goal: zqxjkv_ephemeral_draft_title".to_string(),
            category: Some(THREAD_CATEGORY_GOALS.to_string()),
            body: "zqxjkv_ephemeral_draft_body".to_string(),
            author_id: "operator".to_string(),
            author_model: None,
            pinned: false,
            tags: vec!["goal".to_string(), THREAD_TAG_GOAL_DRAFT.to_string()],
        })
        .await
        .expect("create goal draft thread");
    let draft_reply = store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: thread_channel(&draft_thread.id),
            author_id: "dev-a".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "zqxjkv_ephemeral_draft_reply".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Mcp,
            external_ref: None,
        })
        .await
        .expect("post draft reply");

    let regular_thread = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "zqxjkv_visible_goal_thread".to_string(),
            category: Some(THREAD_CATEGORY_GOALS.to_string()),
            body: "Normal tracking thread for an active goal.".to_string(),
            author_id: "operator".to_string(),
            author_model: None,
            pinned: false,
            tags: vec!["goal".to_string()],
        })
        .await
        .expect("create regular goal thread");

    for q in [
        "zqxjkv_ephemeral_draft_title".to_string(),
        "ephemeral_draft_body".to_string(),
        "zqxjkv_ephemeral_draft_reply".to_string(),
        format!("#{}", draft_reply.seq),
    ] {
        let hits = store
            .search_chat(ChatSearchQuery {
                query: q.clone(),
                project_slug: Some("bridge".to_string()),
                scope: SearchScope::All,
                limit: 20,
            })
            .await
            .expect("search chat");
        assert!(
            hits.is_empty(),
            "expected goal-draft thread/reply hidden for query '{q}', got {hits:?}"
        );
    }

    let visible_hits = store
        .search_chat(ChatSearchQuery {
            query: "zqxjkv_visible_goal_thread".to_string(),
            project_slug: Some("bridge".to_string()),
            scope: SearchScope::Threads,
            limit: 20,
        })
        .await
        .expect("search regular goal thread");
    assert_eq!(visible_hits.len(), 1);
    assert_eq!(
        visible_hits[0].thread_id.as_deref(),
        Some(regular_thread.id.as_str())
    );
}

fn checklist_goal_input(title: &str, thread_id: Option<String>) -> CreateGoal {
    CreateGoal {
        project_slug: "bridge".to_string(),
        title: title.to_string(),
        statement: "Deliver reliable sub-10ms responses.".to_string(),
        kind: GoalKind::Checklist,
        status: Some(GoalStatus::Draft),
        metric_name: None,
        metric_unit: None,
        direction: None,
        verify_suite: None,
        baseline_value: None,
        target_value: None,
        checklist: Vec::new(),
        daily_turn_budget: None,
        checkin_cadence: None,
        stop_after_flat_checkins: None,
        thread_id,
        created_by: "dev-a".to_string(),
    }
}

async fn assert_draft_promoted_to_tracking_thread(
    store: &SqliteStore,
    draft: &ForumThread,
    goal_title: &str,
) {
    let goal = store
        .create_goal(checklist_goal_input(goal_title, Some(draft.id.clone())))
        .await
        .expect("create goal from draft");
    let tracking_tid = goal.thread_id.clone().expect("goal tracking thread_id");
    assert_ne!(tracking_tid, draft.id);

    let tracking = store.get_thread(&tracking_tid).await.unwrap();
    assert_eq!(tracking.title, goal_title);
    assert_eq!(tracking.category, THREAD_CATEGORY_GOALS);
    assert_eq!(tracking.tags, vec!["goal".to_string()]);
    assert!(tracking.archived_at.is_none());
    assert!(
        tracking
            .body
            .contains("Deliver reliable sub-10ms responses.")
    );
    assert!(
        tracking
            .body
            .contains(&format!("bridge://thread/{}", draft.id))
    );

    let hits = store
        .search_chat(ChatSearchQuery {
            query: goal_title.to_string(),
            project_slug: Some("bridge".to_string()),
            scope: SearchScope::Threads,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].thread_id.as_deref(), Some(tracking_tid.as_str()));

    let archived_draft = store.get_thread(&draft.id).await.unwrap();
    assert!(archived_draft.archived_at.is_some());
    assert!(
        archived_draft
            .tags
            .iter()
            .any(|t| t == THREAD_TAG_GOAL_DRAFT)
    );
    let draft_query = draft.title.trim_start_matches("Goal: ").to_string();
    let draft_hits = store
        .search_chat(ChatSearchQuery {
            query: draft_query,
            project_slug: Some("bridge".to_string()),
            scope: SearchScope::All,
            limit: 10,
        })
        .await
        .unwrap();
    assert!(
        draft_hits.is_empty(),
        "draft should be hidden from search, got {draft_hits:?}"
    );

    // Closing reply in archived draft succeeds without unarchiving it.
    store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: thread_channel(&draft.id),
            author_id: "dev-a".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: format!("Created draft goal — follow in bridge://thread/{tracking_tid}"),
            mentions: Vec::new(),
            source: MessageSource::Mcp,
            external_ref: None,
        })
        .await
        .expect("post closing reply to archived draft");
    assert!(
        store
            .get_thread(&draft.id)
            .await
            .unwrap()
            .archived_at
            .is_some()
    );
}

#[tokio::test]
async fn create_goal_from_draft_session_creates_visible_tracking_thread_and_archives_draft() {
    let store = setup_store().await;
    let tagged_draft = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Goal: zqxephemeralalpha".to_string(),
            category: Some(THREAD_CATEGORY_GOALS.to_string()),
            body: "Collaborative crafting notes".to_string(),
            author_id: "operator".to_string(),
            author_model: None,
            pinned: false,
            tags: vec!["goal".to_string(), THREAD_TAG_GOAL_DRAFT.to_string()],
        })
        .await
        .expect("create tagged draft thread");
    let legacy_draft = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Goal: zqxephemeralbeta".to_string(),
            category: Some(THREAD_CATEGORY_GOALS.to_string()),
            body: "@dev-a Let's craft and agree on a new goal for **Bridge** (`bridge`) in this thread."
                .to_string(),
            author_id: "operator".to_string(),
            author_model: None,
            pinned: false,
            tags: vec!["goal".to_string()],
        })
        .await
        .expect("create legacy draft thread");

    assert_draft_promoted_to_tracking_thread(&store, &tagged_draft, "wkpvisiblealpha").await;
    assert_draft_promoted_to_tracking_thread(&store, &legacy_draft, "wkpvisiblebeta").await;
}

#[tokio::test]
async fn create_goal_with_regular_thread_binds_directly_without_archiving() {
    let store = setup_store().await;
    let regular_discussion = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Existing architecture discussion".to_string(),
            category: Some(THREAD_CATEGORY_GOALS.to_string()),
            body: "Normal non-draft thread for an explicit binding.".to_string(),
            author_id: "operator".to_string(),
            author_model: None,
            pinned: false,
            tags: vec!["goal".to_string()],
        })
        .await
        .expect("create regular discussion thread");

    let explicit = store
        .create_goal(checklist_goal_input(
            "Explicit Thread Goal",
            Some(regular_discussion.id.clone()),
        ))
        .await
        .expect("create goal bound to regular thread");
    assert_eq!(
        explicit.thread_id.as_deref(),
        Some(regular_discussion.id.as_str())
    );
    assert!(
        store
            .get_thread(&regular_discussion.id)
            .await
            .unwrap()
            .archived_at
            .is_none()
    );
}

#[tokio::test]
async fn delete_goal_archives_attached_goal_draft_thread_but_preserves_normal_goal_thread() {
    let store = setup_store().await;
    let draft_thread = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Goal: Ephemeral craft".to_string(),
            category: Some(THREAD_CATEGORY_GOALS.to_string()),
            body: "Crafting session".to_string(),
            author_id: "operator".to_string(),
            author_model: None,
            pinned: false,
            tags: vec!["goal".to_string(), THREAD_TAG_GOAL_DRAFT.to_string()],
        })
        .await
        .expect("create draft thread");

    let regular = store
        .create_goal(checklist_goal_input("Regular Goal", None))
        .await
        .expect("create regular goal");
    let regular_tid = regular.thread_id.clone().expect("auto thread");

    let rebound = store
        .create_goal(checklist_goal_input("Rebound To Draft", None))
        .await
        .expect("create goal to rebind");
    store
        .update_goal(
            &rebound.id,
            UpdateGoal {
                thread_id: Some(draft_thread.id.clone()),
                ..Default::default()
            },
            "operator",
            true,
        )
        .await
        .expect("attach draft thread via update_goal");

    store.delete_goal(&rebound.id).await.unwrap();
    store.delete_goal(&regular.id).await.unwrap();

    assert!(
        store
            .get_thread(&draft_thread.id)
            .await
            .unwrap()
            .archived_at
            .is_some(),
        "ephemeral goal-draft thread should be archived when its goal is deleted"
    );
    assert!(
        store
            .get_thread(&regular_tid)
            .await
            .unwrap()
            .archived_at
            .is_none(),
        "regular goal tracking thread should stay unarchived"
    );
}
