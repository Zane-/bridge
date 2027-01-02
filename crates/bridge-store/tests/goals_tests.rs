//! Goals, many-to-many `goal_links`, and append-only `goal_evidence` invariants.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::assert_is_empty,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;

use bridge_core::{
    AddGoalLink, AdvanceGoalMeeting, AgentRole, BridgeError, BridgeStore, ChatSearchQuery,
    ClaimDispatch, CompleteDispatchRun, CreateAttachment, CreateGoal, CreateGoalCheckin,
    CreateGoalMeeting, CreateItem, CreateMilestone, CreateThread, CreateVerificationRun,
    DecideApproval, DispatchRunState, FinalizeGoalCheckin, ForumThread,
    GOAL_AUTO_RESUME_EXTERNAL_REF_PREFIX, GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX, GOAL_MEETING_NOTE_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_RECAP_EXTERNAL_REF_PREFIX, GOAL_PLAN_EXTERNAL_REF_PREFIX,
    GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX, GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX,
    GOAL_STEP_SIGNOFF_APPROVE_OPTION, GOAL_STEP_SIGNOFF_ITERATE_OPTION,
    GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX, GoalAutonomyLevel, GoalCheckinCadence,
    GoalCheckinTrigger, GoalChecklistItem, GoalCrewMember, GoalCrewRole, GoalDirection,
    GoalEvidenceSource, GoalExperimentStatus, GoalFilter, GoalKind, GoalLinkKind,
    GoalMeetingPostMode, GoalMeetingRecap, GoalMeetingScheduleKind, GoalMeetingStatus,
    GoalMeetingTriggerKind, GoalStatus, GoalStepSubmissionStatus, GoalStopReason, HubEvent,
    ItemKind, ItemStatus, MAX_GOAL_STEERING_FOCUS_CHARS, MessageSource, PermissionProfile,
    PostMessage, Priority, RecordGoalEvidence, SYSTEM_AUTHOR_ID, SearchScope, SessionState,
    SubmitGoalStep, THREAD_CATEGORY_GOALS, THREAD_TAG_GOAL_DRAFT, UpdateGoal, UpdateGoalAutonomy,
    UpdateItem, UpdateVerificationRun, UpsertGoalExperiment, UpsertGoalMeetingConfig,
    UpsertProject, VerificationState, thread_channel,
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
            needs_human: false,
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
            needs_human: false,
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
                checklist_item_id: None,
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
                checklist_item_id: None,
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
            checklist_item_id: None,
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
        needs_human: false,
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
            checklist_item_id: None,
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
        needs_human: false,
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
                checklist_item_id: None,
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
            ..Default::default()
        },
    )
    .await;
    assert!(!updated.autonomy.agent_edits && !updated.autonomy.auto_merge);
    assert_eq!(updated.autonomy.autonomy_level, GoalAutonomyLevel::Advise);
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
        auto_merge: Some(true),
        ..Default::default()
    };
    set(open.id.clone(), opt_in.clone()).await;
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

#[tokio::test]
async fn goal_autonomy_crew_and_checklist_link_tagging_persist_cleanly() {
    let store = setup_store().await;
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Autonomous checklist goal".to_string(),
            statement: "Ship verified milestones.".to_string(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![
                GoalChecklistItem {
                    id: "step-1".to_string(),
                    text: "Implement core engine".to_string(),
                    done: false,
                    proof: None,
                },
                GoalChecklistItem {
                    id: "step-2".to_string(),
                    text: "Verify end to end".to_string(),
                    done: false,
                    proof: None,
                },
            ],
            daily_turn_budget: Some(15),
            checkin_cadence: Some(GoalCheckinCadence::Every6h),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".to_string(),
        })
        .await
        .expect("create goal");

    let updated = store
        .set_goal_autonomy(
            &goal.id,
            UpdateGoalAutonomy {
                autonomy_level: Some(GoalAutonomyLevel::FullAuto),
                max_concurrent_tasks: Some(3),
                crew: Some(vec![
                    GoalCrewMember {
                        agent_id: "Agent-A".to_string(),
                        role: GoalCrewRole::Lead,
                    },
                    GoalCrewMember {
                        agent_id: "agent-a".to_string(),
                        role: GoalCrewRole::Critic,
                    },
                    GoalCrewMember {
                        agent_id: "agent-b".to_string(),
                        role: GoalCrewRole::Builder,
                    },
                ]),
                ..Default::default()
            },
        )
        .await
        .expect("set full auto autonomy");
    assert_eq!(updated.autonomy.autonomy_level, GoalAutonomyLevel::FullAuto);
    assert!(updated.autonomy.agent_edits);
    assert!(updated.autonomy.auto_drive);
    assert!(updated.autonomy.auto_merge);
    assert!(updated.autonomy.auto_resume_daily);
    assert_eq!(updated.autonomy.max_concurrent_tasks, 3);
    assert_eq!(updated.autonomy.crew.len(), 2);
    assert_eq!(updated.autonomy.crew[0].agent_id, "Agent-A");
    assert_eq!(updated.autonomy.crew[1].role, GoalCrewRole::Builder);

    // Link a task to a specific checklist step; invalid checklist ID is rejected.
    let task = store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Build core".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Ready),
            priority: Priority::P1,
            description: String::new(),
            author_id: "agent-a".to_string(),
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
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .expect("create task");
    assert!(matches!(
        store
            .add_goal_link(AddGoalLink {
                goal_id: goal.id.clone(),
                target_kind: GoalLinkKind::Item,
                target_id: task.id.clone(),
                checklist_item_id: Some("missing-step".to_string()),
                created_by: "agent-a".to_string(),
            })
            .await,
        Err(BridgeError::InvalidInput(_))
    ));
    let link = store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: task.id.clone(),
            checklist_item_id: Some("step-1".to_string()),
            created_by: "agent-a".to_string(),
        })
        .await
        .expect("add link with checklist_item_id");
    assert_eq!(link.checklist_item_id.as_deref(), Some("step-1"));
    // Re-adding without checklist_item_id preserves existing checklist_item_id.
    let kept = store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: task.id,
            checklist_item_id: None,
            created_by: "agent-a".to_string(),
        })
        .await
        .expect("idempotent relink");
    assert_eq!(kept.checklist_item_id.as_deref(), Some("step-1"));
}

#[tokio::test]
async fn goal_meeting_configs_and_meeting_lifecycle_crud_and_dedup() {
    let store = setup_store().await;
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Meeting test goal".to_string(),
            statement: String::new(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: Vec::new(),
            daily_turn_budget: Some(20),
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "operator".to_string(),
        })
        .await
        .expect("create goal");

    let cfg = store
        .upsert_goal_meeting_config(UpsertGoalMeetingConfig {
            id: None,
            goal_id: goal.id.clone(),
            title: "Crew Strategy Sync".to_string(),
            enabled: true,
            schedule_kind: GoalMeetingScheduleKind::Interval,
            interval_mins: Some(360),
            participants: vec![
                GoalCrewMember {
                    agent_id: "agent-a".to_string(),
                    role: GoalCrewRole::Lead,
                },
                GoalCrewMember {
                    agent_id: "agent-b".to_string(),
                    role: GoalCrewRole::Builder,
                },
            ],
            scribe_agent_id: Some("agent-a".to_string()),
            agenda_prompt: "Review blockers and plan next wave.".to_string(),
            discussion_rounds: 2,
            max_turns: 8,
            allow_actions: true,
            post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
        })
        .await
        .expect("upsert meeting config");
    assert_eq!(cfg.title, "Crew Strategy Sync");
    assert_eq!(cfg.interval_mins, Some(360));
    assert_eq!(
        store
            .list_goal_meeting_configs(&goal.id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .list_enabled_goal_meeting_configs()
            .await
            .unwrap()
            .len(),
        1
    );

    // Update existing config in place.
    let updated_cfg = store
        .upsert_goal_meeting_config(UpsertGoalMeetingConfig {
            id: Some(cfg.id.clone()),
            goal_id: goal.id.clone(),
            title: "Crew Sync v2".to_string(),
            enabled: true,
            schedule_kind: GoalMeetingScheduleKind::OnQueueEmpty,
            interval_mins: None,
            participants: cfg.participants.clone(),
            scribe_agent_id: cfg.scribe_agent_id.clone(),
            agenda_prompt: cfg.agenda_prompt.clone(),
            discussion_rounds: 2,
            max_turns: 10,
            allow_actions: true,
            post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
        })
        .await
        .expect("update meeting config");
    assert_eq!(updated_cfg.id, cfg.id);
    assert_eq!(updated_cfg.title, "Crew Sync v2");

    // Start a meeting run; duplicate trigger_ref and skip_if_active deduplicate cleanly.
    let meeting = store
        .create_goal_meeting(CreateGoalMeeting {
            goal_id: goal.id.clone(),
            config_id: Some(cfg.id.clone()),
            title: updated_cfg.title.clone(),
            trigger_kind: GoalMeetingTriggerKind::Manual,
            trigger_ref: "manual:1".to_string(),
            post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
            transcript_thread_id: None,
            participants: updated_cfg.participants.clone(),
            scribe_agent_id: updated_cfg.scribe_agent_id.clone(),
            agenda_prompt: updated_cfg.agenda_prompt.clone(),
            allow_actions: true,
            discussion_rounds: 2,
            max_turns: 10,
            skip_if_active: true,
        })
        .await
        .expect("create meeting")
        .expect("new meeting");
    assert_eq!(meeting.status, GoalMeetingStatus::Discussing);
    assert_eq!(meeting.current_round, 1);
    assert_eq!(store.list_active_goal_meetings().await.unwrap().len(), 1);
    // Starting updates config.last_run_at.
    assert!(
        store
            .get_goal_meeting_config(&cfg.id)
            .await
            .unwrap()
            .unwrap()
            .last_run_at
            .is_some()
    );
    // Second active meeting skipped when skip_if_active = true.
    assert!(
        store
            .create_goal_meeting(CreateGoalMeeting {
                goal_id: goal.id.clone(),
                config_id: Some(cfg.id.clone()),
                title: "Duplicate".to_string(),
                trigger_kind: GoalMeetingTriggerKind::Manual,
                trigger_ref: "manual:2".to_string(),
                post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
                transcript_thread_id: None,
                participants: Vec::new(),
                scribe_agent_id: None,
                agenda_prompt: String::new(),
                allow_actions: true,
                discussion_rounds: 1,
                max_turns: 4,
                skip_if_active: true,
            })
            .await
            .unwrap()
            .is_none()
    );

    // Advance meeting through discussion -> committing -> finalized with recap.
    let committing = store
        .advance_goal_meeting(
            &meeting.id,
            AdvanceGoalMeeting {
                status: Some(GoalMeetingStatus::Committing),
                current_round: Some(2),
                speaker_index: Some(0),
                turns_taken: Some(4),
                active_run_id: Some("run-scribe-1".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("advance to committing");
    assert_eq!(committing.status, GoalMeetingStatus::Committing);
    assert_eq!(committing.active_run_id.as_deref(), Some("run-scribe-1"));

    let recap = GoalMeetingRecap {
        summary: "Agreed on milestone breakdown.".to_string(),
        decisions: vec!["Split parser and storage".to_string()],
        tasks_created: vec!["task-1".to_string()],
        blockers: Vec::new(),
        experiments_proposed: vec!["Test batch inserts".to_string()],
        needs_human: Vec::new(),
    };
    let finalized = store
        .finalize_goal_meeting(&meeting.id, recap.clone(), Some(42))
        .await
        .expect("finalize meeting");
    assert_eq!(finalized.status, GoalMeetingStatus::Completed);
    assert_eq!(finalized.recap, Some(recap));
    assert_eq!(finalized.recap_message_seq, Some(42));
    assert!(finalized.active_run_id.is_none());
    assert!(finalized.completed_at.is_some());
    assert!(store.list_active_goal_meetings().await.unwrap().is_empty());

    // Cancelling an already completed meeting returns Conflict; cancelling an active meeting works.
    assert!(matches!(
        store.cancel_goal_meeting(&meeting.id, None).await,
        Err(BridgeError::Conflict(_))
    ));
    let m2 = store
        .create_goal_meeting(CreateGoalMeeting {
            goal_id: goal.id.clone(),
            config_id: None,
            title: "Cancelable".to_string(),
            trigger_kind: GoalMeetingTriggerKind::Manual,
            trigger_ref: "manual:cancel".to_string(),
            post_mode: GoalMeetingPostMode::GoalThreadInline,
            transcript_thread_id: None,
            participants: Vec::new(),
            scribe_agent_id: None,
            agenda_prompt: String::new(),
            allow_actions: false,
            discussion_rounds: 1,
            max_turns: 4,
            skip_if_active: true,
        })
        .await
        .unwrap()
        .unwrap();
    let cancelled = store
        .cancel_goal_meeting(&m2.id, Some("Operator cancelled"))
        .await
        .expect("cancel active meeting");
    assert_eq!(cancelled.status, GoalMeetingStatus::Cancelled);
    assert_eq!(cancelled.error.as_deref(), Some("Operator cancelled"));

    // Deleting the config preserves historical meetings (ON DELETE SET NULL).
    assert!(
        store
            .delete_goal_meeting_config(&goal.id, &cfg.id)
            .await
            .unwrap()
    );
    let historic = store.get_goal_meeting(&meeting.id).await.unwrap().unwrap();
    assert!(historic.config_id.is_none());
}

#[tokio::test]
async fn goal_step_submissions_deduplicate_and_reconcile_approve_and_iterate() {
    let store = setup_store().await;
    let mut rx = store.subscribe();
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Qualitative delivery".to_string(),
            statement: "Complete both checklist steps.".to_string(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![
                GoalChecklistItem {
                    id: "step-a".to_string(),
                    text: "Ship onboarding flow".to_string(),
                    done: false,
                    proof: None,
                },
                GoalChecklistItem {
                    id: "step-b".to_string(),
                    text: "Ship billing checks".to_string(),
                    done: false,
                    proof: None,
                },
            ],
            daily_turn_budget: Some(10),
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "operator".to_string(),
        })
        .await
        .expect("create checklist goal");

    // 1. Submit step-a; second submission while pending deduplicates to same card.
    let sub_a = store
        .create_goal_step_submission(SubmitGoalStep {
            goal_id: goal.id.clone(),
            checklist_item_id: "step-a".to_string(),
            submitted_by: "agent-a".to_string(),
            summary: "Implemented and verified onboarding flow.".to_string(),
            proof: Some("commit abcdef123".to_string()),
            attachment_ids: Vec::new(),
            item_ids: Vec::new(),
        })
        .await
        .expect("submit step-a");
    assert_eq!(sub_a.status, GoalStepSubmissionStatus::PendingReview);
    let apr_a = sub_a.approval_id.clone().expect("approval_id");

    let dup_a = store
        .create_goal_step_submission(SubmitGoalStep {
            goal_id: goal.id.clone(),
            checklist_item_id: "step-a".to_string(),
            submitted_by: "agent-b".to_string(),
            summary: "Duplicate submission".to_string(),
            proof: None,
            attachment_ids: Vec::new(),
            item_ids: Vec::new(),
        })
        .await
        .expect("deduped submission");
    assert_eq!(dup_a.id, sub_a.id);
    assert_eq!(dup_a.approval_id.as_deref(), Some(apr_a.as_str()));

    // 2. Human requests iteration with feedback.
    store
        .decide_approval(DecideApproval {
            approval_id: apr_a.clone(),
            decision: GOAL_STEP_SIGNOFF_ITERATE_OPTION.to_string(),
            selected_options: vec![GOAL_STEP_SIGNOFF_ITERATE_OPTION.to_string()],
            other_text: None,
            note: Some("Please add empty-state screenshot.".to_string()),
            allowed_command: None,
            decided_by: "operator".to_string(),
            decided_by_role: Some(AgentRole::Admin),
            source: MessageSource::Web,
        })
        .await
        .expect("decide iterate");
    assert_eq!(
        store
            .list_unapplied_goal_step_signoff_decisions()
            .await
            .unwrap(),
        vec![apr_a.clone()]
    );
    let iter_outcome = store
        .apply_goal_step_signoff_decision(&apr_a)
        .await
        .expect("reconcile iterate")
        .expect("outcome");
    assert_eq!(
        iter_outcome.submission.status,
        GoalStepSubmissionStatus::ChangesRequested
    );
    assert_eq!(
        iter_outcome.submission.reviewer_notes.as_deref(),
        Some("Please add empty-state screenshot.")
    );
    assert!(!iter_outcome.goal.checklist[0].done);
    assert!(!iter_outcome.target_met);

    // 3. Agent resubmits step-a and human verifies & checks off.
    let sub_a2 = store
        .create_goal_step_submission(SubmitGoalStep {
            goal_id: goal.id.clone(),
            checklist_item_id: "step-a".to_string(),
            submitted_by: "agent-a".to_string(),
            summary: "Added screenshot and re-ran suite.".to_string(),
            proof: Some("commit fedcba987".to_string()),
            attachment_ids: Vec::new(),
            item_ids: Vec::new(),
        })
        .await
        .expect("resubmit step-a");
    assert_ne!(sub_a2.id, sub_a.id);
    let apr_a2 = sub_a2.approval_id.clone().expect("approval_id 2");
    store
        .decide_approval(DecideApproval {
            approval_id: apr_a2.clone(),
            decision: GOAL_STEP_SIGNOFF_APPROVE_OPTION.to_string(),
            selected_options: vec![GOAL_STEP_SIGNOFF_APPROVE_OPTION.to_string()],
            other_text: None,
            note: Some("Looks good!".to_string()),
            allowed_command: None,
            decided_by: "operator".to_string(),
            decided_by_role: Some(AgentRole::Admin),
            source: MessageSource::Web,
        })
        .await
        .expect("approve step-a");
    let approved_a = store
        .apply_goal_step_signoff_decision(&apr_a2)
        .await
        .expect("reconcile approve")
        .expect("outcome");
    assert_eq!(
        approved_a.submission.status,
        GoalStepSubmissionStatus::Approved
    );
    assert!(approved_a.goal.checklist[0].done);
    assert_eq!(
        approved_a.goal.checklist[0].proof.as_deref(),
        Some("commit fedcba987")
    );
    assert_eq!(approved_a.goal.progress_pct, Some(50));
    assert!(!approved_a.target_met);
    assert_eq!(
        store
            .list_goal_evidence(&goal.id, Some(GoalEvidenceSource::Checklist), 10)
            .await
            .unwrap()
            .len(),
        1
    );

    // Submitting an already-done step returns Conflict.
    assert!(matches!(
        store
            .create_goal_step_submission(SubmitGoalStep {
                goal_id: goal.id.clone(),
                checklist_item_id: "step-a".to_string(),
                submitted_by: "agent-a".to_string(),
                summary: "Already done".to_string(),
                proof: None,
                attachment_ids: Vec::new(),
                item_ids: Vec::new(),
            })
            .await,
        Err(BridgeError::Conflict(_))
    ));

    // Approving final step sets target_met = true.
    let sub_b = store
        .create_goal_step_submission(SubmitGoalStep {
            goal_id: goal.id.clone(),
            checklist_item_id: "step-b".to_string(),
            submitted_by: "agent-b".to_string(),
            summary: "Billing checks verified.".to_string(),
            proof: Some("pytest green".to_string()),
            attachment_ids: Vec::new(),
            item_ids: Vec::new(),
        })
        .await
        .expect("submit step-b");
    let apr_b = sub_b.approval_id.clone().expect("apr_b");
    store
        .decide_approval(DecideApproval {
            approval_id: apr_b.clone(),
            decision: GOAL_STEP_SIGNOFF_APPROVE_OPTION.to_string(),
            selected_options: vec![GOAL_STEP_SIGNOFF_APPROVE_OPTION.to_string()],
            other_text: None,
            note: None,
            allowed_command: None,
            decided_by: "operator".to_string(),
            decided_by_role: Some(AgentRole::Admin),
            source: MessageSource::Web,
        })
        .await
        .expect("approve step-b");
    let approved_b = store
        .apply_goal_step_signoff_decision(&apr_b)
        .await
        .expect("reconcile step-b")
        .expect("outcome b");
    assert!(approved_b.target_met);
    assert_eq!(approved_b.goal.progress_pct, Some(100));

    let mut saw_approval = false;
    let mut saw_goal = false;
    let mut step_submitted_events = 0usize;
    while let Ok(evt) = rx.try_recv() {
        match evt {
            HubEvent::ApprovalUpdated(_) => saw_approval = true,
            HubEvent::GoalUpdated { goal_id, .. } if goal_id == goal.id => saw_goal = true,
            HubEvent::GoalEvent {
                project_slug,
                goal_id,
                event_kind,
                payload,
            } if project_slug == "bridge"
                && goal_id == goal.id
                && event_kind == "step_submitted" =>
            {
                assert!(payload["submission_id"].is_string());
                assert!(payload["checklist_item_id"].is_string());
                assert!(payload["submitted_by"].is_string());
                assert!(payload["approval_id"].is_string());
                step_submitted_events += 1;
            }
            _ => {}
        }
    }
    assert!(saw_approval && saw_goal);
    // Step-a initial + step-a resubmission after iterate + step-b (deduped retry must NOT emit!).
    assert_eq!(step_submitted_events, 3);

    // BridgeStore::emit_event broadcasts directly to live subscribers.
    store.emit_event(HubEvent::GoalEvent {
        project_slug: "bridge".to_string(),
        goal_id: goal.id.clone(),
        event_kind: "pr_merged".to_string(),
        payload: serde_json::json!({ "pr_number": 99 }),
    });
    let emitted = rx.try_recv().expect("emit_event should deliver HubEvent");
    assert!(matches!(
        emitted,
        HubEvent::GoalEvent {
            ref project_slug,
            ref goal_id,
            ref event_kind,
            ref payload,
        } if project_slug == "bridge"
            && goal_id == &goal.id
            && event_kind == "pr_merged"
            && payload["pr_number"] == 99
    ));
}

#[tokio::test]
async fn goal_experiments_and_daily_budget_auto_resume_and_activity_flat_streak() {
    let store = setup_store().await;
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Checklist with activity and budget".to_string(),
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
                id: "s1".to_string(),
                text: "Ship feature".to_string(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(5),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(2),
            thread_id: None,
            created_by: "operator".to_string(),
        })
        .await
        .expect("create goal");
    store
        .set_goal_autonomy(
            &goal.id,
            UpdateGoalAutonomy {
                auto_resume_daily: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("enable auto_resume_daily");

    // 1. Experiments CRUD + delta calculation + memory_id preservation.
    let exp = store
        .upsert_goal_experiment(UpsertGoalExperiment {
            id: None,
            goal_id: goal.id.clone(),
            title: "Batch index updates".to_string(),
            hypothesis: "Cuts write latency in half.".to_string(),
            status: GoalExperimentStatus::Running,
            branch: Some("exp/batch-idx".to_string()),
            item_id: None,
            pr_number: Some(42),
            baseline_value: Some(100.0),
            result_value: Some(48.5),
            attachment_ids: Vec::new(),
            outcome_notes: None,
            memory_id: None,
            proposed_by: "agent-a".to_string(),
        })
        .await
        .expect("create experiment");
    assert_eq!(exp.delta, Some(-51.5));

    let kept = store
        .upsert_goal_experiment(UpsertGoalExperiment {
            id: Some(exp.id.clone()),
            goal_id: goal.id.clone(),
            title: exp.title.clone(),
            hypothesis: exp.hypothesis.clone(),
            status: GoalExperimentStatus::Kept,
            branch: exp.branch.clone(),
            item_id: None,
            pr_number: Some(42),
            baseline_value: Some(100.0),
            result_value: Some(48.5),
            attachment_ids: Vec::new(),
            outcome_notes: Some("Confirmed 2x speedup on main.".to_string()),
            memory_id: Some("mem-123".to_string()),
            proposed_by: "agent-a".to_string(),
        })
        .await
        .expect("update experiment");
    assert_eq!(kept.status, GoalExperimentStatus::Kept);
    assert_eq!(kept.memory_id.as_deref(), Some("mem-123"));
    assert_eq!(
        store
            .list_goal_experiments(&goal.id, Some(GoalExperimentStatus::Kept), 20)
            .await
            .unwrap()
            .len(),
        1
    );

    // 2. Active linked work inside a linked milestone prevents flat_streak increment on finalize.
    let ms = store
        .create_milestone(CreateMilestone {
            project_slug: "bridge".to_string(),
            title: "Wave 1".to_string(),
            description: String::new(),
            status: None,
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "operator".to_string(),
        })
        .await
        .expect("milestone");
    store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Milestone,
            target_id: ms.id.clone(),
            checklist_item_id: None,
            created_by: "operator".to_string(),
        })
        .await
        .expect("link milestone");
    let active_task = store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Active work".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::InProgress),
            priority: Priority::P1,
            description: String::new(),
            author_id: "agent-a".to_string(),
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
            needs_human: false,
            milestone_id: Some(ms.id.clone()),
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .expect("active task");

    // Round 1 establishes baseline; Round 2 sees active linked milestone task so flat_streak stays 0.
    for round in 1..=2 {
        let c = store
            .create_goal_checkin(CreateGoalCheckin {
                goal_id: goal.id.clone(),
                trigger_kind: GoalCheckinTrigger::Manual,
                trigger_ref: format!("manual:{round}"),
                target_sha: None,
                verification_run_id: None,
                expected_command: Vec::new(),
                turns_used_today: 1,
                summary: String::new(),
                skip_if_pending: false,
            })
            .await
            .unwrap()
            .unwrap();
        let (fin, g, _) = store
            .finalize_goal_checkin(FinalizeGoalCheckin {
                checkin_id: c.id,
                parsed_metric: None,
                verification_run_id: None,
                evidence_summary: String::new(),
                expected_sha: None,
                recorded_by: "bridge".to_string(),
                turns_used_today: 1,
                summary: format!("Round {round}"),
                cancel: false,
                allow_flat_increment: true,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fin.flat_streak, 0, "round {round} should not stall");
        assert_eq!(g.status, GoalStatus::Active);
    }

    // Mark task ready (no longer active) and exhaust daily budget -> paused with BudgetExhausted.
    store
        .update_item(
            &active_task.id,
            UpdateItem {
                status: Some(ItemStatus::Ready),
                ..Default::default()
            },
        )
        .await
        .expect("idle task");
    let c3 = store
        .create_goal_checkin(CreateGoalCheckin {
            goal_id: goal.id.clone(),
            trigger_kind: GoalCheckinTrigger::Manual,
            trigger_ref: "manual:budget".to_string(),
            target_sha: None,
            verification_run_id: None,
            expected_command: Vec::new(),
            turns_used_today: 5,
            summary: String::new(),
            skip_if_pending: false,
        })
        .await
        .unwrap()
        .unwrap();
    let (_, paused_goal, _) = store
        .finalize_goal_checkin(FinalizeGoalCheckin {
            checkin_id: c3.id,
            parsed_metric: None,
            verification_run_id: None,
            evidence_summary: String::new(),
            expected_sha: None,
            recorded_by: "bridge".to_string(),
            turns_used_today: 5,
            summary: "Budget hit".to_string(),
            cancel: false,
            allow_flat_increment: true,
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(paused_goal.status, GoalStatus::Paused);
    assert_eq!(
        paused_goal.paused_reason,
        Some(GoalStopReason::BudgetExhausted)
    );
    let paused_at = paused_goal.paused_at.clone().expect("paused_at recorded");
    let same_day = &paused_at[..10];

    // Same UTC date: NOT due for auto-resume.
    assert!(
        store
            .list_budget_paused_goals_due_for_daily_resume(same_day)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .auto_resume_budget_paused_goal(&goal.id, same_day)
            .await
            .unwrap()
            .is_none()
    );

    // Future UTC date: due for auto-resume, and atomically resumes with cleared pause metadata.
    let due = store
        .list_budget_paused_goals_due_for_daily_resume("2099-01-01")
        .await
        .unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].id, goal.id);
    assert_eq!(due[0].links.len(), 1);

    let resumed = store
        .auto_resume_budget_paused_goal(&goal.id, "2099-01-01")
        .await
        .unwrap()
        .expect("auto-resumed");
    assert_eq!(resumed.status, GoalStatus::Active);
    assert_eq!(resumed.paused_reason, None);
    assert_eq!(resumed.paused_at, None);

    // A manual human pause has paused_reason = None and is NEVER auto-resumed.
    let manually_paused = store
        .update_goal(
            &goal.id,
            UpdateGoal {
                status: Some(GoalStatus::Paused),
                ..Default::default()
            },
            "operator",
            true,
        )
        .await
        .expect("manual pause");
    assert_eq!(manually_paused.paused_reason, None);
    assert!(
        store
            .list_budget_paused_goals_due_for_daily_resume("2099-01-01")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn non_hub_callers_cannot_spoof_reserved_goal_external_ref_prefixes() {
    let store = setup_store().await;
    let reserved_prefixes = [
        GOAL_PLAN_EXTERNAL_REF_PREFIX,
        GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX,
        GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX,
        GOAL_MEETING_RECAP_EXTERNAL_REF_PREFIX,
        GOAL_MEETING_NOTE_EXTERNAL_REF_PREFIX,
        GOAL_AUTO_RESUME_EXTERNAL_REF_PREFIX,
        GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX,
        GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX,
        GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX,
    ];

    for (idx, prefix) in reserved_prefixes.iter().enumerate() {
        let ext_ref = format!("{prefix}test-{idx}");

        // MCP / Web callers and spoofed System authors must be rejected.
        for (source, author_id) in [
            (MessageSource::Mcp, "agent-a"),
            (MessageSource::Web, "operator"),
            (MessageSource::System, "agent-a"),
        ] {
            let err = store
                .post_message(PostMessage {
                    project_slug: "bridge".to_string(),
                    channel: "general".to_string(),
                    author_id: author_id.to_string(),
                    author_display: None,
                    author_role: Some(AgentRole::Agent),
                    body: "spoof attempt".to_string(),
                    mentions: Vec::new(),
                    source,
                    external_ref: Some(ext_ref.clone()),
                })
                .await
                .expect_err("non-hub caller must not post reserved goal external_ref");
            assert!(
                matches!(err, BridgeError::InvalidInput(_)),
                "expected InvalidInput for {prefix} ({source:?}/{author_id}), got {err:?}"
            );
        }

        // Hub system author succeeds with the same reserved external_ref.
        let posted = store
            .post_message(PostMessage {
                project_slug: "bridge".to_string(),
                channel: "general".to_string(),
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_display: Some("Bridge".to_string()),
                author_role: Some(AgentRole::Agent),
                body: "legit hub wakeup".to_string(),
                mentions: Vec::new(),
                source: MessageSource::System,
                external_ref: Some(ext_ref.clone()),
            })
            .await
            .expect("hub system author may post reserved goal external_ref");
        assert_eq!(posted.external_ref.as_deref(), Some(ext_ref.as_str()));
    }
}

#[tokio::test]
async fn goal_steering_focus_and_live_turn_usage_roundtrip() {
    let store = setup_store().await;
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Speed up query planner".to_string(),
            statement: "Reduce p95 latency.".to_string(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Draft),
            metric_name: Some("p95".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".to_string()),
            baseline_value: Some(120.0),
            target_value: Some(30.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(12),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".to_string(),
        })
        .await
        .expect("create goal");
    assert_eq!(goal.steering_focus, None);
    assert_eq!(goal.turns_used_today, 0);
    assert!(goal.turns_by_agent.is_empty());

    // Non-admin cannot set or clear steering_focus even on Draft goals.
    let err = store
        .update_goal(
            &goal.id,
            UpdateGoal {
                steering_focus: Some("agent spoof".to_string()),
                ..Default::default()
            },
            "agent-a",
            false,
        )
        .await
        .expect_err("non-admin must be rejected");
    assert!(matches!(err, BridgeError::Forbidden));

    // Exceeding MAX_GOAL_STEERING_FOCUS_CHARS is rejected with InvalidInput.
    let too_long = "x".repeat(MAX_GOAL_STEERING_FOCUS_CHARS + 1);
    let err = store
        .update_goal(
            &goal.id,
            UpdateGoal {
                steering_focus: Some(too_long),
                ..Default::default()
            },
            "operator",
            true,
        )
        .await
        .expect_err("oversized steering_focus must fail");
    assert!(matches!(err, BridgeError::InvalidInput(_)));

    // Admin can set steering_focus across statuses and clear it.
    let with_focus = store
        .update_goal(
            &goal.id,
            UpdateGoal {
                status: Some(GoalStatus::Active),
                steering_focus: Some("  Focus on index scans first  ".to_string()),
                ..Default::default()
            },
            "operator",
            true,
        )
        .await
        .expect("admin sets steering_focus");
    assert_eq!(
        with_focus.steering_focus.as_deref(),
        Some("Focus on index scans first")
    );

    // Link a work item and record live dispatch runs on both the goal's thread and linked item.
    let linked_item = store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Optimize scan".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Ready),
            priority: Priority::P1,
            description: String::new(),
            author_id: "operator".to_string(),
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
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .expect("create linked item");
    store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: linked_item.id.clone(),
            checklist_item_id: None,
            created_by: "operator".to_string(),
        })
        .await
        .expect("link item");

    let thread_scope = thread_channel(with_focus.thread_id.as_deref().expect("goal thread"));
    let item_scope = format!("item:{}", linked_item.id);
    let mut seq = 100i64;
    let mut record_run = |agent: &str, scope: &str, state: DispatchRunState| {
        seq += 1;
        let trigger_seq = seq;
        let agent = agent.to_string();
        let scope = scope.to_string();
        let store = &store;
        async move {
            let claimed = store
                .claim_dispatch(ClaimDispatch {
                    agent_id: agent.clone(),
                    project_slug: "bridge".to_string(),
                    scope_key: scope.clone(),
                    reply_channel: scope,
                    runtime: "mock".to_string(),
                    cwd: "/tmp".to_string(),
                    worktree_branch: None,
                    permission_profile: PermissionProfile::ReadReviewReply,
                    preassigned_session_id: None,
                    trigger_seq,
                    trigger_source: MessageSource::Web,
                    trigger_author_id: "operator".to_string(),
                    trigger_author_role: Some(AgentRole::Admin),
                    coalesced_seqs: Vec::new(),
                    worker_id: "worker-1".to_string(),
                    force_rotate: false,
                    streams_events: false,
                })
                .await
                .expect("claim dispatch");
            assert!(claimed.claimed, "claim failed: {:?}", claimed.reason);
            let run = claimed.run.expect("run");
            store
                .complete_dispatch_run(CompleteDispatchRun {
                    run_id: run.id,
                    run_state: state,
                    session_state: SessionState::Idle,
                    session_id: None,
                    clear_session_id: false,
                    last_dispatched_seq: Some(trigger_seq),
                    human_triggered: true,
                    summary: None,
                    error: None,
                    expected_agent_id: Some(agent),
                    expected_worker_id: Some("worker-1".to_string()),
                    worktree_branch: None,
                    usage: None,
                })
                .await
                .expect("complete run");
        }
    };

    // 2 turns by agent-a on goal thread/item, 1 by agent-b on linked item, 1 retired (excluded),
    // and 1 on an unrelated channel scope (excluded).
    record_run("agent-a", &thread_scope, DispatchRunState::Succeeded).await;
    record_run("agent-a", &item_scope, DispatchRunState::Failed).await;
    record_run("agent-b", &item_scope, DispatchRunState::Succeeded).await;
    record_run("agent-b", &thread_scope, DispatchRunState::Retired).await;
    record_run("agent-c", "channel:general", DispatchRunState::Succeeded).await;

    let expected_by_agent =
        BTreeMap::from([("agent-a".to_string(), 2u32), ("agent-b".to_string(), 1u32)]);

    let fetched = store
        .get_goal(&goal.id)
        .await
        .expect("get_goal")
        .expect("present");
    assert_eq!(fetched.turns_used_today, 3);
    assert_eq!(fetched.turns_by_agent, expected_by_agent);

    let listed = store
        .list_goals(GoalFilter {
            project_slug: "bridge".to_string(),
            status: None,
        })
        .await
        .expect("list_goals");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].turns_used_today, 3);
    assert_eq!(listed[0].turns_by_agent, expected_by_agent);

    let autonomy_updated = store
        .set_goal_autonomy(
            &goal.id,
            UpdateGoalAutonomy {
                auto_drive: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("set_goal_autonomy");
    assert_eq!(autonomy_updated.turns_used_today, 3);
    assert_eq!(autonomy_updated.turns_by_agent, expected_by_agent);

    let cleared = store
        .update_goal(
            &goal.id,
            UpdateGoal {
                clear_steering_focus: true,
                ..Default::default()
            },
            "operator",
            true,
        )
        .await
        .expect("clear steering_focus");
    assert_eq!(cleared.steering_focus, None);
    assert_eq!(cleared.turns_used_today, 3);
    assert_eq!(cleared.turns_by_agent, expected_by_agent);
}

#[tokio::test]
async fn work_item_needs_human_and_promote_backlog_item_to_ready() {
    let store = setup_store().await;
    let mut rx = store.subscribe();

    let mk =
        |title: &str, status: ItemStatus, needs_human: bool, pr_number: Option<u64>, ro: bool| {
            CreateItem {
                project_slug: "bridge".to_string(),
                external_id: None,
                title: title.to_string(),
                kind: ItemKind::Task,
                status: Some(status),
                priority: Priority::P1,
                description: String::new(),
                author_id: "operator".to_string(),
                author_model: None,
                pr_number,
                pr_url: None,
                branch: None,
                head_sha: None,
                checks_status: None,
                is_draft: false,
                is_fork: false,
                parent_id: None,
                blocked_by: Vec::new(),
                acceptance_criteria: Vec::new(),
                external_readonly: ro,
                needs_human,
                milestone_id: None,
                from_github_sync: false,
                allow_checks_event: false,
            }
        };

    // Eligible backlog item promotes atomically and emits HubEvent::ItemUpdated.
    let eligible = store
        .create_item(mk(
            "Auto-promotable",
            ItemStatus::Backlog,
            false,
            None,
            false,
        ))
        .await
        .expect("eligible item");
    assert!(!eligible.needs_human);
    while rx.try_recv().is_ok() {}

    let promoted = store
        .promote_backlog_item_to_ready(&eligible.id)
        .await
        .expect("promote eligible")
        .expect("should promote");
    assert_eq!(promoted.status, ItemStatus::Ready);
    assert!(!promoted.needs_human);

    let mut saw_updated = false;
    while let Ok(ev) = rx.try_recv() {
        if let HubEvent::ItemUpdated(item) = ev
            && item.id == eligible.id
            && item.status == ItemStatus::Ready
        {
            saw_updated = true;
        }
    }
    assert!(saw_updated, "expected HubEvent::ItemUpdated on promotion");

    // Second promote on already-ready item is a no-op returning None.
    assert!(
        store
            .promote_backlog_item_to_ready(&eligible.id)
            .await
            .expect("second promote")
            .is_none()
    );

    // needs_human = true blocks promotion until cleared via update_item.
    let human_gated = store
        .create_item(mk(
            "Needs operator key",
            ItemStatus::Backlog,
            true,
            None,
            false,
        ))
        .await
        .expect("human gated item");
    assert!(human_gated.needs_human);
    assert!(
        store
            .promote_backlog_item_to_ready(&human_gated.id)
            .await
            .expect("promote gated")
            .is_none()
    );
    let cleared = store
        .update_item(
            &human_gated.id,
            UpdateItem {
                needs_human: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("clear needs_human");
    assert!(!cleared.needs_human);
    let promoted_after_clear = store
        .promote_backlog_item_to_ready(&human_gated.id)
        .await
        .expect("promote after clear")
        .expect("now eligible");
    assert_eq!(promoted_after_clear.status, ItemStatus::Ready);

    // Archived, PR-backed, and external_readonly backlog items must not promote.
    let archived = store
        .create_item(mk(
            "Archived backlog",
            ItemStatus::Backlog,
            false,
            None,
            false,
        ))
        .await
        .expect("archived");
    store
        .update_item(
            &archived.id,
            UpdateItem {
                archived: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("archive item");
    let pr_backed = store
        .create_item(mk(
            "PR backlog",
            ItemStatus::Backlog,
            false,
            Some(77),
            false,
        ))
        .await
        .expect("pr backed");
    let readonly = store
        .create_item(mk(
            "Readonly backlog",
            ItemStatus::Backlog,
            false,
            None,
            true,
        ))
        .await
        .expect("readonly");

    for blocked_id in [&archived.id, &pr_backed.id, &readonly.id] {
        assert!(
            store
                .promote_backlog_item_to_ready(blocked_id)
                .await
                .expect("promote ineligible")
                .is_none(),
            "ineligible item {blocked_id} must not be promoted"
        );
    }
}

#[tokio::test]
async fn last_goal_meeting_completed_at_tracks_max_across_completed_meetings() {
    let store = setup_store().await;
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Meeting cooldown goal".to_string(),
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
                id: "s1".to_string(),
                text: "Ship wave".to_string(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(10),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".to_string(),
        })
        .await
        .expect("create goal");

    // No meetings yet -> None.
    assert_eq!(
        store
            .last_goal_meeting_completed_at(&goal.id)
            .await
            .expect("empty"),
        None
    );

    // Active and cancelled meetings do not count.
    let m_cancelled = store
        .create_goal_meeting(CreateGoalMeeting {
            goal_id: goal.id.clone(),
            config_id: None,
            title: "Cancelled sync".to_string(),
            trigger_kind: GoalMeetingTriggerKind::Manual,
            trigger_ref: "manual:cancel".to_string(),
            post_mode: GoalMeetingPostMode::GoalThreadInline,
            transcript_thread_id: None,
            participants: Vec::new(),
            scribe_agent_id: None,
            agenda_prompt: String::new(),
            allow_actions: true,
            discussion_rounds: 1,
            max_turns: 4,
            skip_if_active: false,
        })
        .await
        .expect("create cancelled")
        .expect("meeting");
    assert_eq!(
        store
            .last_goal_meeting_completed_at(&goal.id)
            .await
            .expect("discussing"),
        None
    );
    store
        .cancel_goal_meeting(&m_cancelled.id, Some("aborted"))
        .await
        .expect("cancel");
    assert_eq!(
        store
            .last_goal_meeting_completed_at(&goal.id)
            .await
            .expect("cancelled"),
        None
    );

    // First completed meeting sets timestamp; second completed meeting advances MAX(completed_at).
    let m1 = store
        .create_goal_meeting(CreateGoalMeeting {
            goal_id: goal.id.clone(),
            config_id: None,
            title: "Sync 1".to_string(),
            trigger_kind: GoalMeetingTriggerKind::Manual,
            trigger_ref: "manual:1".to_string(),
            post_mode: GoalMeetingPostMode::GoalThreadInline,
            transcript_thread_id: None,
            participants: Vec::new(),
            scribe_agent_id: None,
            agenda_prompt: String::new(),
            allow_actions: true,
            discussion_rounds: 1,
            max_turns: 4,
            skip_if_active: false,
        })
        .await
        .expect("create m1")
        .expect("m1");
    let fin1 = store
        .finalize_goal_meeting(
            &m1.id,
            GoalMeetingRecap {
                summary: "Wave 1 planned".to_string(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("finalize m1");
    let ts1 = fin1.completed_at.clone().expect("m1 completed_at");
    assert_eq!(
        store
            .last_goal_meeting_completed_at(&goal.id)
            .await
            .expect("after m1")
            .as_deref(),
        Some(ts1.as_str())
    );

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let m2 = store
        .create_goal_meeting(CreateGoalMeeting {
            goal_id: goal.id.clone(),
            config_id: None,
            title: "Sync 2".to_string(),
            trigger_kind: GoalMeetingTriggerKind::OnMerge,
            trigger_ref: "merge:2".to_string(),
            post_mode: GoalMeetingPostMode::GoalThreadInline,
            transcript_thread_id: None,
            participants: Vec::new(),
            scribe_agent_id: None,
            agenda_prompt: String::new(),
            allow_actions: true,
            discussion_rounds: 1,
            max_turns: 4,
            skip_if_active: false,
        })
        .await
        .expect("create m2")
        .expect("m2");
    let fin2 = store
        .finalize_goal_meeting(
            &m2.id,
            GoalMeetingRecap {
                summary: "Wave 2 planned".to_string(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("finalize m2");
    let ts2 = fin2.completed_at.clone().expect("m2 completed_at");
    assert!(ts2 >= ts1);
    assert_eq!(
        store
            .last_goal_meeting_completed_at(&goal.id)
            .await
            .expect("after m2")
            .as_deref(),
        Some(ts2.as_str())
    );
}

#[tokio::test]
async fn finalize_goal_meeting_emits_meeting_completed_once_on_active_transition() {
    let store = setup_store().await;

    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".into(),
            title: "Meeting completion event dedup".into(),
            statement: "Emit meeting_completed strictly once".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "s1".into(),
                text: "Ship".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(20),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await
        .expect("create goal");

    let meeting = store
        .create_goal_meeting(CreateGoalMeeting {
            goal_id: goal.id.clone(),
            config_id: None,
            title: "Sync".into(),
            trigger_kind: GoalMeetingTriggerKind::Manual,
            trigger_ref: "manual:event-dedup".into(),
            post_mode: GoalMeetingPostMode::GoalThreadInline,
            transcript_thread_id: None,
            participants: Vec::new(),
            scribe_agent_id: None,
            agenda_prompt: String::new(),
            allow_actions: true,
            discussion_rounds: 1,
            max_turns: 4,
            skip_if_active: false,
        })
        .await
        .expect("create meeting")
        .expect("meeting");

    let mut rx = store.subscribe();
    let recap = GoalMeetingRecap {
        summary: "Decided on implementation".into(),
        decisions: vec!["Ship v2".into()],
        ..Default::default()
    };

    // First finalize transitions active -> completed and emits exactly one meeting_completed event.
    store
        .finalize_goal_meeting(&meeting.id, recap.clone(), None)
        .await
        .expect("first finalize");
    // Second idempotent finalize (e.g. recap_message_seq backfill) must NOT re-emit meeting_completed.
    store
        .finalize_goal_meeting(&meeting.id, recap, Some(99))
        .await
        .expect("second finalize");

    let mut completed_events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let HubEvent::GoalEvent {
            project_slug,
            goal_id,
            event_kind,
            payload,
        } = ev
            && event_kind == "meeting_completed"
        {
            assert_eq!(project_slug, "bridge");
            assert_eq!(goal_id, goal.id);
            completed_events.push(payload);
        }
    }
    assert_eq!(completed_events.len(), 1);
    assert_eq!(completed_events[0]["meeting_id"], meeting.id);
    assert_eq!(completed_events[0]["summary"], "Decided on implementation");
    assert_eq!(completed_events[0]["decisions_count"], 1);
}
