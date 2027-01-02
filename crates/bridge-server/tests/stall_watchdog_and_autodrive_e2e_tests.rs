//! End-to-end tests for the stall watchdog, `GET /api/stalled`, milestone `auto_drive`
//! (REST CRUD + `work_queue::run_queue_pass`), and branch-owning PR wakeup routing.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use std::time::Duration;

use anyhow::{Context, Result};
use bridge_core::{
    AUTOPILOT_EXTERNAL_REF_PREFIX, AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, AcceptanceCriterion,
    AddGoalLink, AgentRole, ApprovalFilter, ApprovalKind, ApprovalOptionInput, ApprovalState,
    AutopilotAction, AutopilotTrigger, ClaimDispatch, ClaimItem, CompleteDispatchRun,
    CreateApproval, CreateAutopilotRule, CreateGoal, CreateInvite, CreateItem, CreateMilestone,
    DispatchRunState, GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX, GoalAutonomyLevel, GoalCrewMember,
    GoalCrewRole, GoalKind, GoalLinkKind, GoalStatus, HandOutTask, HandoutState, ItemKind,
    ItemStatus, MAX_AUTO_DRIVE_FINISHED_ATTEMPTS, MILESTONE_HUMAN_CHECK_ACTION_KIND,
    MILESTONE_HUMAN_CHECK_PAUSE_OPTION, MILESTONE_HUMAN_CHECK_RESUME_OPTION, MemberRole,
    MessageSource, MilestoneStatus, Origin, PermissionProfile, PostMessage, Priority,
    ProjectDispatchSettingsPatch, ReadMessagesFilter, RedeemInvite, RegisterAgent, ReleaseItem,
    ReviewVerdict, SYSTEM_AUTHOR_ID, SessionState, StallKind, StalledItem, SubmitReview,
    UpdateGoal, UpdateGoalAutonomy, UpdateItem, UpdateMilestone, UpsertProject,
    WORK_QUEUE_EXTERNAL_REF_PREFIX, WorkItem, ac_open_on_merge_children_external_ref,
    ac_open_on_merge_pr_external_ref, format_timestamp, goal_auto_drive_shift_id,
    milestone_auto_drive_shift_id,
};
use bridge_dispatch::{DispatchConfig, is_bridge_system_work_wakeup};
use bridge_server::AuthConfig;
use bridge_server::autopilots::run_autopilot_worker;
use bridge_server::stall_watchdog::{
    MAX_DAILY_STALL_WAKEUPS_PER_PROJECT, detect_stalled_items, resolve_branch_owning_item_channel,
    run_stall_watchdog_pass,
};
use bridge_server::work_queue::run_queue_pass;
use jiff::{Timestamp, ToSpan};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::common::TestServer;

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

async fn seed_project(server: &TestServer, slug: &str, repo: Option<&str>) -> Result<()> {
    server
        .store
        .upsert_project(UpsertProject {
            slug: slug.to_string(),
            name: slug.to_uppercase(),
            repo: repo.map(ToString::to_string),
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    Ok(())
}

async fn register_agent(server: &TestServer, id: &str, model: &str) -> Result<()> {
    server
        .store
        .register_agent(RegisterAgent {
            agent_id: id.to_string(),
            display_name: id.to_string(),
            model: model.to_string(),
            environment: "linux".to_string(),
            capabilities: vec!["rust".to_string()],
            avatar_url: None,
        })
        .await?;
    Ok(())
}

fn new_item(project_slug: &str, title: &str, kind: ItemKind) -> CreateItem {
    CreateItem {
        project_slug: project_slug.to_string(),
        external_id: None,
        title: title.to_string(),
        kind,
        status: Some(ItemStatus::Ready),
        priority: Priority::P2,
        description: String::new(),
        author_id: "ada".to_string(),
        author_model: Some("claude-sonnet-4".to_string()),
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
    }
}

/// Creates a `session_route` (and completed or active dispatch run) bound to `scope_key` and
/// `worktree_branch` for `agent_id`.
async fn seed_branch_route(
    server: &TestServer,
    project_slug: &str,
    agent_id: &str,
    scope_key: &str,
    branch: &str,
    keep_active: bool,
) -> Result<String> {
    let trigger = server
        .store
        .post_message(PostMessage {
            project_slug: project_slug.to_string(),
            channel: scope_key.to_string(),
            author_id: "owner".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: format!("@{agent_id} start work on {branch}"),
            mentions: vec![agent_id.to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let claim = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: agent_id.to_string(),
            project_slug: project_slug.to_string(),
            scope_key: scope_key.to_string(),
            reply_channel: scope_key.to_string(),
            runtime: "mock".to_string(),
            cwd: "/tmp/repo".to_string(),
            worktree_branch: Some(branch.to_string()),
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            trigger_seq: trigger.seq,
            trigger_source: MessageSource::Web,
            trigger_author_id: "owner".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-1".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await?;
    let run_id = claim.run.context("claimed dispatch run")?.id;
    if !keep_active {
        server
            .store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id: run_id.clone(),
                run_state: DispatchRunState::Succeeded,
                session_state: SessionState::Idle,
                session_id: Some("sess-1".to_string()),
                clear_session_id: false,
                last_dispatched_seq: Some(trigger.seq),
                human_triggered: true,
                summary: Some("finished".to_string()),
                error: None,
                expected_agent_id: None,
                expected_worker_id: None,
                worktree_branch: Some(branch.to_string()),
                usage: None,
            })
            .await?;
    }
    Ok(run_id)
}

fn dispatch_config_for_alpha(allow_edit: bool) -> DispatchConfig {
    DispatchConfig::from_toml_str(&format!(
        r#"
enabled = true

[projects.alpha]
enabled = true
cwd = "/tmp/alpha"
allow_agent_worktree_edit = {allow_edit}

[[agents]]
agent_id = "ada"
runtime = "claude"
enabled = true
allowed_projects = ["alpha"]
permission_profile = "worktree_edit"
max_concurrent = 1
daily_turn_cap = 10

[[agents]]
agent_id = "bo"
runtime = "claude"
enabled = true
allowed_projects = ["alpha"]
permission_profile = "worktree_edit"
max_concurrent = 1
daily_turn_cap = 10
"#
    ))
    .expect("valid test dispatch config")
}

async fn wait_for_channel_message(
    server: &TestServer,
    project_slug: &str,
    channel: &str,
    needle: &str,
) -> Result<bridge_core::Message> {
    for _ in 0..40 {
        let msgs = server
            .store
            .read_messages(ReadMessagesFilter {
                project_slug: Some(project_slug.to_string()),
                channel: Some(channel.to_string()),
                ..ReadMessagesFilter::default()
            })
            .await?;
        if let Some(found) = msgs.into_iter().find(|m| m.body.contains(needle)) {
            return Ok(found);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    anyhow::bail!("timed out waiting for '{needle}' in {project_slug}/#{channel}");
}

#[tokio::test]
async fn detects_all_five_stall_kinds_and_serves_filtered_member_isolated_api() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, owner) = server.mint_token("owner", AgentRole::Admin).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    seed_project(&server, "beta", Some("acme/beta")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "neon", "gemini-3-pro").await?;

    let m1 = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "M1".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "owner".to_string(),
        })
        .await?;

    // 1. ExpiredLease (in m1, alpha)
    let mut expired_input = new_item("alpha", "Expired lease task", ItemKind::Task);
    expired_input.milestone_id = Some(m1.id.clone());
    let expired_item = server.store.create_item(expired_input).await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: expired_item.id.clone(),
            agent_id: "ada".to_string(),
            lease_secs: Some(0),
            note: Some("short lease".to_string()),
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    // 2. QuietInProgress (unscheduled, alpha, live 2h lease)
    let quiet_item = server
        .store
        .create_item(new_item("alpha", "Quiet WIP task", ItemKind::Task))
        .await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: quiet_item.id.clone(),
            agent_id: "ada".to_string(),
            lease_secs: Some(7_200),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    // 3. ApprovedUnmerged (in m1, alpha)
    let mut approved_pr_input = new_item("alpha", "Ready PR", ItemKind::Pr);
    approved_pr_input.milestone_id = Some(m1.id.clone());
    approved_pr_input.status = Some(ItemStatus::InReview);
    approved_pr_input.pr_number = Some(41);
    approved_pr_input.head_sha = Some(SHA_A.to_string());
    approved_pr_input.checks_status = Some("green".to_string());
    let approved_pr = server.store.create_item(approved_pr_input).await?;
    server
        .store
        .submit_review(SubmitReview {
            item_id: approved_pr.id.clone(),
            reviewer_id: "neon".to_string(),
            reviewer_model: Some("gemini-3-pro".to_string()),
            head_sha: SHA_A.to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "LGTM".to_string(),
            findings: Vec::new(),
            github_comment_url: None,
            from_github_sync: false,
        })
        .await?;

    // Control: GitHub-synced approval alone must NOT flag ApprovedUnmerged
    let mut gh_sync_pr_input = new_item("alpha", "GH synced approval PR", ItemKind::Pr);
    gh_sync_pr_input.status = Some(ItemStatus::InReview);
    gh_sync_pr_input.pr_number = Some(44);
    gh_sync_pr_input.head_sha = Some(SHA_A.to_string());
    gh_sync_pr_input.checks_status = Some("green".to_string());
    let gh_sync_pr = server.store.create_item(gh_sync_pr_input).await?;
    server
        .store
        .submit_review(SubmitReview {
            item_id: gh_sync_pr.id.clone(),
            reviewer_id: "neon".to_string(),
            reviewer_model: Some("gemini-3-pro".to_string()),
            head_sha: SHA_A.to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "Synced".to_string(),
            findings: Vec::new(),
            github_comment_url: None,
            from_github_sync: true,
        })
        .await?;

    // 4a. UnaddressedReviewOrConflict via ChangesRequested
    let mut creq_pr_input = new_item("alpha", "Needs review fixes", ItemKind::Pr);
    creq_pr_input.status = Some(ItemStatus::ChangesRequested);
    creq_pr_input.pr_number = Some(42);
    creq_pr_input.head_sha = Some(SHA_B.to_string());
    let creq_pr = server.store.create_item(creq_pr_input).await?;

    // 4b. UnaddressedReviewOrConflict via merge conflicts
    let mut conflict_pr_input = new_item("alpha", "Conflicting PR", ItemKind::Pr);
    conflict_pr_input.status = Some(ItemStatus::InReview);
    conflict_pr_input.pr_number = Some(43);
    conflict_pr_input.head_sha = Some(SHA_B.to_string());
    let conflict_pr = server.store.create_item(conflict_pr_input).await?;
    server
        .store
        .update_item(
            &conflict_pr.id,
            UpdateItem {
                has_conflicts: Some(true),
                ..UpdateItem::default()
            },
        )
        .await?;

    // 5a. StaleBlockerRef via resolved blocked_by
    let mut done_blocker_input = new_item("alpha", "Done dependency", ItemKind::Task);
    done_blocker_input.status = Some(ItemStatus::Closed);
    let done_blocker = server.store.create_item(done_blocker_input).await?;
    let mut stale_blocked_by_input = new_item("alpha", "Blocked by closed", ItemKind::Task);
    stale_blocked_by_input.status = Some(ItemStatus::Blocked);
    stale_blocked_by_input.blocked_by = vec![done_blocker.id.clone()];
    stale_blocked_by_input.milestone_id = Some(m1.id.clone());
    let stale_blocked_by = server.store.create_item(stale_blocked_by_input).await?;

    // 5b. StaleBlockerRef via merged #PR mention in description
    let mut merged_pr_input = new_item("alpha", "Merged base PR", ItemKind::Pr);
    merged_pr_input.status = Some(ItemStatus::Merged);
    merged_pr_input.pr_number = Some(99);
    merged_pr_input.from_github_sync = true;
    server.store.create_item(merged_pr_input).await?;
    let mut stale_pr_ref_input = new_item("alpha", "Waiting on base", ItemKind::Task);
    stale_pr_ref_input.status = Some(ItemStatus::Blocked);
    stale_pr_ref_input.description = "Blocked until PR #99 lands".to_string();
    let stale_pr_ref = server.store.create_item(stale_pr_ref_input).await?;

    // Control: external_readonly blocked item must NOT flag StaleBlockerRef
    let mut readonly_blocked = new_item("alpha", "External blocked", ItemKind::Task);
    readonly_blocked.status = Some(ItemStatus::Blocked);
    readonly_blocked.blocked_by = vec![done_blocker.id.clone()];
    readonly_blocked.external_readonly = true;
    server.store.create_item(readonly_blocked).await?;

    // Hidden project `beta` also has an expired lease item to verify member isolation.
    let beta_item = server
        .store
        .create_item(new_item("beta", "Secret beta stalled task", ItemKind::Task))
        .await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: beta_item.id.clone(),
            agent_id: "ada".to_string(),
            lease_secs: Some(0),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    // Verify thresholds at now + 10m (only immediate kinds: ExpiredLease + StaleBlockerRef)
    let now = Timestamp::now();
    let at_10m = detect_stalled_items(
        server.store.as_ref(),
        Some("alpha"),
        now.checked_add(10.minutes())?,
    )
    .await?;
    assert!(
        at_10m
            .iter()
            .any(|s| s.item_id == expired_item.id && s.kind == StallKind::ExpiredLease)
    );
    assert!(
        at_10m
            .iter()
            .any(|s| s.item_id == stale_blocked_by.id && s.kind == StallKind::StaleBlockerRef)
    );
    assert!(
        at_10m
            .iter()
            .any(|s| s.item_id == stale_pr_ref.id && s.kind == StallKind::StaleBlockerRef)
    );
    assert!(
        !at_10m.iter().any(|s| matches!(
            s.kind,
            StallKind::QuietInProgress
                | StallKind::ApprovedUnmerged
                | StallKind::UnaddressedReviewOrConflict
        )),
        "timed kinds should not fire at +10m: {at_10m:?}"
    );

    // At now + 20m: ApprovedUnmerged fires (>15m), but 30m/45m kinds still do not.
    let at_20m = detect_stalled_items(
        server.store.as_ref(),
        Some("alpha"),
        now.checked_add(20.minutes())?,
    )
    .await?;
    assert!(
        at_20m
            .iter()
            .any(|s| s.item_id == approved_pr.id && s.kind == StallKind::ApprovedUnmerged)
    );
    assert!(!at_20m.iter().any(|s| s.item_id == gh_sync_pr.id));
    assert!(
        !at_20m
            .iter()
            .any(|s| s.kind == StallKind::UnaddressedReviewOrConflict)
    );
    assert!(!at_20m.iter().any(|s| s.kind == StallKind::QuietInProgress));

    // At now + 50m: all 5 StallKinds are detected!
    let at_50m = detect_stalled_items(
        server.store.as_ref(),
        Some("alpha"),
        now.checked_add(50.minutes())?,
    )
    .await?;
    assert!(
        at_50m
            .iter()
            .any(|s| s.item_id == expired_item.id && s.kind == StallKind::ExpiredLease)
    );
    assert!(
        at_50m
            .iter()
            .any(|s| s.item_id == quiet_item.id && s.kind == StallKind::QuietInProgress)
    );
    assert!(
        at_50m
            .iter()
            .any(|s| s.item_id == approved_pr.id && s.kind == StallKind::ApprovedUnmerged)
    );
    assert!(
        at_50m
            .iter()
            .any(|s| s.item_id == creq_pr.id && s.kind == StallKind::UnaddressedReviewOrConflict)
    );
    assert!(
        at_50m.iter().any(
            |s| s.item_id == conflict_pr.id && s.kind == StallKind::UnaddressedReviewOrConflict
        )
    );
    assert!(
        at_50m
            .iter()
            .any(|s| s.item_id == stale_blocked_by.id && s.kind == StallKind::StaleBlockerRef)
    );
    assert!(
        at_50m
            .iter()
            .any(|s| s.item_id == stale_pr_ref.id && s.kind == StallKind::StaleBlockerRef)
    );

    // Active run on `item:<expired_item>` suppresses ExpiredLease detection.
    seed_branch_route(
        &server,
        "alpha",
        "ada",
        &format!("item:{}", expired_item.id),
        "feat/expired-active",
        true,
    )
    .await?;
    let after_active = detect_stalled_items(
        server.store.as_ref(),
        Some("alpha"),
        now.checked_add(50.minutes())?,
    )
    .await?;
    assert!(
        !after_active.iter().any(|s| s.item_id == expired_item.id),
        "active run must suppress expired lease stall"
    );

    // REST GET /api/stalled filtering (owner sees alpha + beta)
    let all_val = server.get_json("/api/stalled", Some(&owner)).await?;
    let all: Vec<StalledItem> = serde_json::from_value(all_val)?;
    assert!(all.iter().any(|s| s.project_slug == "alpha"));
    assert!(all.iter().any(|s| s.project_slug == "beta"));

    let alpha_m1_val = server
        .get_json(
            &format!("/api/stalled?project=alpha&milestone_id={}", m1.id),
            Some(&owner),
        )
        .await?;
    let alpha_m1: Vec<StalledItem> = serde_json::from_value(alpha_m1_val)?;
    assert_eq!(alpha_m1.len(), 1);
    assert_eq!(alpha_m1[0].item_id, stale_blocked_by.id);

    let alpha_unscheduled_val = server
        .get_json("/api/stalled?project=alpha&milestone_id=none", Some(&owner))
        .await?;
    let alpha_unscheduled: Vec<StalledItem> = serde_json::from_value(alpha_unscheduled_val)?;
    assert_eq!(alpha_unscheduled.len(), 1);
    assert_eq!(alpha_unscheduled[0].item_id, stale_pr_ref.id);

    // Invited viewer on `alpha` ONLY: GET /api/stalled must never leak `beta`.
    let invite = server
        .post_expect_json(
            "/api/projects/alpha/invites",
            Some(&owner),
            json!({ "role": "viewer" }),
            StatusCode::CREATED,
        )
        .await?;
    let code = invite["code"].as_str().unwrap();
    let redeemed = server
        .post_expect_json(
            "/api/invites/redeem",
            None,
            json!({ "code": code, "display_name": "Sam Viewer", "handle": "sam-viewer" }),
            StatusCode::CREATED,
        )
        .await?;
    let member_token = redeemed["token"].as_str().unwrap();

    let member_all_val = server.get_json("/api/stalled", Some(member_token)).await?;
    let member_all: Vec<StalledItem> = serde_json::from_value(member_all_val)?;
    assert_eq!(member_all.len(), 2);
    assert!(
        member_all.iter().all(|s| s.project_slug == "alpha"),
        "member must never see hidden project beta: {member_all:?}"
    );
    let beta_status = server
        .get_status("/api/stalled?project=beta", Some(member_token))
        .await?;
    assert_eq!(beta_status, StatusCode::FORBIDDEN);

    // Sanity check role enum is exercised
    let _ = MemberRole::Viewer;
    Ok(())
}

#[tokio::test]
async fn stall_watchdog_backoff_caps_budget_pause_and_branch_routing() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;

    let m_auto = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Auto milestone".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: None,
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    // Task outside shift & outside auto_drive: detected, but watchdog must NOT auto-wake.
    let unscheduled_exp = server
        .store
        .create_item(new_item("alpha", "No auto-drive lease", ItemKind::Task))
        .await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: unscheduled_exp.id.clone(),
            agent_id: "ada".to_string(),
            lease_secs: Some(0),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    let t0 = Timestamp::now().checked_add(5.minutes())?;
    assert_eq!(run_stall_watchdog_pass(server.store.as_ref(), t0).await?, 0);

    // Now move the expired-lease task into `m_auto` (Active + auto_drive=true).
    server
        .store
        .update_item(
            &unscheduled_exp.id,
            UpdateItem {
                milestone_id: Some(m_auto.id.clone()),
                title: Some("Fix @all injection in title".to_string()),
                ..UpdateItem::default()
            },
        )
        .await?;

    // Global pause suppresses all stall wakeups.
    server.store.set_dispatch_paused(true, "owner").await?;
    assert_eq!(run_stall_watchdog_pass(server.store.as_ref(), t0).await?, 0);
    server.store.set_dispatch_paused(false, "owner").await?;

    // Attempt 1 immediate at t0
    assert_eq!(run_stall_watchdog_pass(server.store.as_ref(), t0).await?, 1);
    let msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", unscheduled_exp.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(msgs.len(), 1);
    assert!(
        msgs[0]
            .external_ref
            .as_deref()
            .is_some_and(|r| r.starts_with(AUTOPILOT_WORK_EXTERNAL_REF_PREFIX))
    );
    assert_eq!(msgs[0].mentions, vec!["ada".to_string()]);
    assert!(
        msgs[0].body.contains("@\u{200B}all"),
        "untrusted @all in title must be defanged: {}",
        msgs[0].body
    );

    // Exponential backoff: 15m -> 30m -> 60m, max 4 per 24h.
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t0.checked_add(14.minutes())?).await?,
        0
    );
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t0.checked_add(15.minutes())?).await?,
        1
    ); // attempt 2
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t0.checked_add(44.minutes())?).await?,
        0
    );
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t0.checked_add(45.minutes())?).await?,
        1
    ); // attempt 3
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t0.checked_add(104.minutes())?).await?,
        0
    );
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t0.checked_add(105.minutes())?).await?,
        1
    ); // attempt 4
    // Attempt 5 within 24h must be suppressed!
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t0.checked_add(300.minutes())?).await?,
        0
    );

    // Branch-owning routing for PR stall wakeups:
    // Create a parent task owning branch `feat/shared-branch`, and a conflicting PR item on that
    // same branch. The stall wakeup must post into `item:<parent_task>`, NOT `item:<pr_item>`.
    let parent_task = server
        .store
        .create_item(new_item(
            "alpha",
            "Parent task owning branch",
            ItemKind::Task,
        ))
        .await?;
    seed_branch_route(
        &server,
        "alpha",
        "ada",
        &format!("item:{}", parent_task.id),
        "feat/shared-branch",
        false,
    )
    .await?;

    let mut pr_input = new_item("alpha", "Conflicting child PR", ItemKind::Pr);
    pr_input.status = Some(ItemStatus::InReview);
    pr_input.pr_number = Some(55);
    pr_input.branch = Some("feat/shared-branch".to_string());
    pr_input.head_sha = Some(SHA_A.to_string());
    pr_input.parent_id = Some(parent_task.id.clone());
    let pr_item = server.store.create_item(pr_input).await?;
    server
        .store
        .update_item(
            &pr_item.id,
            UpdateItem {
                has_conflicts: Some(true),
                ..UpdateItem::default()
            },
        )
        .await?;

    let t_pr = t0.checked_add(40.minutes())?;
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t_pr).await?,
        1
    );
    let owner_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", parent_task.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert!(
        owner_msgs.iter().any(
            |m| m.body.contains("[Stall: unaddressed_review_or_conflict]")
                && m.body.contains("PR #55")
        ),
        "expected PR stall wakeup in branch-owning channel: {owner_msgs:?}"
    );
    let pr_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", pr_item.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert!(
        pr_msgs.is_empty(),
        "PR item channel should remain empty when branch-owning task channel exists"
    );

    // Daily per-project budget (12 per UTC day):
    // We have already posted 5 stall wakeups on `alpha` on `t0`'s day (4 for expired lease + 1
    // for PR #55). Add 15 stale-blocker items on a fresh project `gamma` to verify the exact 12
    // cap and non-worktree-edit `autopilot:stall:` prefix on `StaleBlockerRef`.
    seed_project(&server, "gamma", Some("acme/gamma")).await?;
    let mut closed_blocker = new_item("gamma", "Closed dep", ItemKind::Task);
    closed_blocker.status = Some(ItemStatus::Closed);
    let closed_dep = server.store.create_item(closed_blocker).await?;
    let mut gamma_items = Vec::new();
    for idx in 0..15 {
        let mut stale_task = new_item("gamma", &format!("Stale blocked #{idx}"), ItemKind::Task);
        stale_task.status = Some(ItemStatus::Blocked);
        stale_task.blocked_by = vec![closed_dep.id.clone()];
        gamma_items.push(server.store.create_item(stale_task).await?);
    }

    let t_budget = t0.checked_add(41.minutes())?;
    let posted_gamma = run_stall_watchdog_pass(server.store.as_ref(), t_budget).await?;
    assert_eq!(
        posted_gamma, MAX_DAILY_STALL_WAKEUPS_PER_PROJECT,
        "daily per-project budget must cap at 12"
    );
    // Second immediate pass on the same day must post 0 because daily budget is exhausted.
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t_budget).await?,
        0
    );

    // Verify StaleBlockerRef uses read-only `autopilot:stall:` (not `autopilot-work:`).
    let sample_gamma_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("gamma".to_string()),
            channel: Some(format!("item:{}", gamma_items[0].id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(sample_gamma_msgs.len(), 1);
    let ext = sample_gamma_msgs[0].external_ref.as_deref().unwrap_or("");
    assert!(
        ext.starts_with(&format!("{AUTOPILOT_EXTERNAL_REF_PREFIX}stall:")),
        "StaleBlockerRef must use read-only reserved prefix, got: {ext}"
    );
    assert!(!is_bridge_system_work_wakeup(&sample_gamma_msgs[0]));

    // Disabled project dispatch is skipped.
    seed_project(&server, "delta", None).await?;
    server
        .store
        .patch_project_dispatch_settings(
            "delta",
            ProjectDispatchSettingsPatch {
                enabled: Some(Some(false)),
                ..ProjectDispatchSettingsPatch::default()
            },
            "owner",
        )
        .await?;
    let mut delta_dep = new_item("delta", "Closed delta dep", ItemKind::Task);
    delta_dep.status = Some(ItemStatus::Closed);
    let delta_dep = server.store.create_item(delta_dep).await?;
    let mut delta_blocked = new_item("delta", "Disabled project stale blocker", ItemKind::Task);
    delta_blocked.status = Some(ItemStatus::Blocked);
    delta_blocked.blocked_by = vec![delta_dep.id.clone()];
    server.store.create_item(delta_blocked).await?;
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t_budget).await?,
        0
    );

    Ok(())
}

#[tokio::test]
async fn milestone_auto_drive_rest_crud_and_work_queue_handout() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, owner) = server.mint_token("owner", AgentRole::Admin).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;

    // REST CRUD: default false on create, explicit true on create, patchable on update.
    let m_default = server
        .post_expect_json(
            "/api/projects/alpha/milestones",
            Some(&owner),
            json!({ "title": "Manual Milestone", "status": "active" }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(m_default["auto_drive"], false);
    let m_manual_id = m_default["id"].as_str().unwrap().to_string();

    let m_auto = server
        .post_expect_json(
            "/api/projects/alpha/milestones",
            Some(&owner),
            json!({ "title": "Auto Milestone", "status": "active", "auto_drive": true }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(m_auto["auto_drive"], true);
    let m_auto_id = m_auto["id"].as_str().unwrap().to_string();

    let m_planned = server
        .post_expect_json(
            "/api/projects/alpha/milestones",
            Some(&owner),
            json!({ "title": "Planned Auto", "status": "planned", "auto_drive": true }),
            StatusCode::CREATED,
        )
        .await?;
    let m_planned_id = m_planned["id"].as_str().unwrap().to_string();

    // PATCH toggles auto_drive cleanly and preserves it on unrelated patches.
    let patched_off: Value = server
        .patch_json(
            &format!("/api/milestones/{m_auto_id}"),
            Some(&owner),
            json!({ "auto_drive": false }),
        )
        .await?
        .json()
        .await?;
    assert_eq!(patched_off["auto_drive"], false);
    let patched_on: Value = server
        .patch_json(
            &format!("/api/milestones/{m_auto_id}"),
            Some(&owner),
            json!({ "auto_drive": true }),
        )
        .await?
        .json()
        .await?;
    assert_eq!(patched_on["auto_drive"], true);
    let renamed: Value = server
        .patch_json(
            &format!("/api/milestones/{m_auto_id}"),
            Some(&owner),
            json!({ "title": "Auto Milestone Renamed" }),
        )
        .await?
        .json()
        .await?;
    assert_eq!(renamed["auto_drive"], true);

    // Seed tasks across auto_drive active, manual active, planned auto_drive, and unscheduled.
    let mut t_auto_1 = new_item("alpha", "Auto task 1", ItemKind::Task);
    t_auto_1.milestone_id = Some(m_auto_id.clone());
    t_auto_1.priority = Priority::P0;
    let t_auto_1 = server.store.create_item(t_auto_1).await?;

    let mut t_auto_2 = new_item("alpha", "Auto task 2", ItemKind::Task);
    t_auto_2.milestone_id = Some(m_auto_id.clone());
    t_auto_2.priority = Priority::P1;
    let t_auto_2 = server.store.create_item(t_auto_2).await?;

    let mut t_manual = new_item("alpha", "Manual milestone task", ItemKind::Task);
    t_manual.milestone_id = Some(m_manual_id);
    t_manual.priority = Priority::P0;
    let t_manual = server.store.create_item(t_manual).await?;

    let mut t_planned = new_item("alpha", "Planned milestone task", ItemKind::Task);
    t_planned.milestone_id = Some(m_planned_id);
    let t_planned = server.store.create_item(t_planned).await?;

    let t_unscheduled = server
        .store
        .create_item(new_item("alpha", "Unscheduled task", ItemKind::Task))
        .await?;

    let cfg = dispatch_config_for_alpha(true);
    let now = Timestamp::now();

    // Opt out `bo` so only `ada` (max_concurrent = 1) is opted in.
    server
        .store
        .set_work_queue_agent_opt_in("alpha", "bo", false, "owner", None)
        .await?;

    // Global pause blocks auto-drive handouts.
    server.store.set_dispatch_paused(true, "owner").await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );
    server.store.set_dispatch_paused(false, "owner").await?;

    // First pass: hands out ONLY `t_auto_1` to `ada` (bo is opted out, ada max_concurrent=1).
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let claimed_1 = server.store.get_item(&t_auto_1.id).await?.unwrap();
    assert_eq!(claimed_1.status, ItemStatus::InProgress);
    assert_eq!(claimed_1.assignee_id.as_deref(), Some("ada"));

    let t1_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", t_auto_1.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(t1_msgs.len(), 1);
    assert!(is_bridge_system_work_wakeup(&t1_msgs[0]));
    assert_eq!(t1_msgs[0].mentions, vec!["ada".to_string()]);

    // Immediate second pass respects `ada`'s concurrency cap (pending auto-drive claim counts).
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );

    // Opt `bo` back in: `t_auto_2` is handed out to `bo`, while non-auto_drive tasks remain ready.
    server
        .store
        .set_work_queue_agent_opt_in("alpha", "bo", true, "owner", None)
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let claimed_2 = server.store.get_item(&t_auto_2.id).await?.unwrap();
    assert_eq!(claimed_2.status, ItemStatus::InProgress);
    assert_eq!(claimed_2.assignee_id.as_deref(), Some("bo"));

    for untouched_id in [&t_manual.id, &t_planned.id, &t_unscheduled.id] {
        let item = server.store.get_item(untouched_id).await?.unwrap();
        assert_eq!(
            item.status,
            ItemStatus::Ready,
            "{untouched_id} stayed ready"
        );
        assert!(item.assignee_id.is_none());
    }

    Ok(())
}

#[tokio::test]
async fn branch_owning_channel_routing_for_ci_failed_ready_merge_and_autopilots() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "bo", "claude-sonnet-4").await?;
    register_agent(&server, "neon", "gemini-3-pro").await?;

    let (tx, rx) = watch::channel(false);
    let worker = tokio::spawn(run_autopilot_worker(server.state.clone(), rx));

    // Parent task owns branch `feat/branch-routing` under `ada`.
    let parent_task = server
        .store
        .create_item(new_item("alpha", "Implement feature", ItemKind::Task))
        .await?;
    // Another open task owned by `bo` on the same branch (must lose to preferred_agent `ada`).
    let other_task = server
        .store
        .create_item(new_item("alpha", "Secondary task", ItemKind::Task))
        .await?;
    seed_branch_route(
        &server,
        "alpha",
        "ada",
        &format!("item:{}", parent_task.id),
        "feat/branch-routing",
        false,
    )
    .await?;
    seed_branch_route(
        &server,
        "alpha",
        "bo",
        &format!("item:{}", other_task.id),
        "feat/branch-routing",
        false,
    )
    .await?;

    let mut pr_input = new_item("alpha", "Feature PR", ItemKind::Pr);
    pr_input.status = Some(ItemStatus::InReview);
    pr_input.pr_number = Some(70);
    pr_input.branch = Some("feat/branch-routing".to_string());
    pr_input.head_sha = Some(SHA_A.to_string());
    pr_input.checks_status = Some("pending".to_string());
    pr_input.parent_id = Some(parent_task.id.clone());
    let pr_item: WorkItem = server.store.create_item(pr_input).await?;

    // Direct ranking check: preferred_agent `ada` -> parent_task; `bo` -> other_task.
    assert_eq!(
        resolve_branch_owning_item_channel(server.store.as_ref(), &pr_item, Some("ada")).await,
        format!("item:{}", parent_task.id)
    );
    assert_eq!(
        resolve_branch_owning_item_channel(server.store.as_ref(), &pr_item, Some("bo")).await,
        format!("item:{}", other_task.id)
    );

    // 1. Trigger `[CI Failed]` via `PrChecksChanged` (allow_checks_event = true)
    server
        .store
        .update_item(
            &pr_item.id,
            UpdateItem {
                checks_status: Some("failing".to_string()),
                allow_checks_event: true,
                ..UpdateItem::default()
            },
        )
        .await?;
    let ci_msg = wait_for_channel_message(
        &server,
        "alpha",
        &format!("item:{}", parent_task.id),
        "[CI Failed]",
    )
    .await?;
    assert_eq!(ci_msg.mentions, vec!["ada".to_string()]);
    assert!(ci_msg.body.contains("PR #70"));

    // 2. Submit opposite-model approval + green checks -> `[Ready to Merge]` lands on parent_task.
    server
        .store
        .submit_review(SubmitReview {
            item_id: pr_item.id.clone(),
            reviewer_id: "neon".to_string(),
            reviewer_model: Some("gemini-3-pro".to_string()),
            head_sha: SHA_A.to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "Looks clean".to_string(),
            findings: Vec::new(),
            github_comment_url: None,
            from_github_sync: false,
        })
        .await?;
    server
        .store
        .update_item(
            &pr_item.id,
            UpdateItem {
                checks_status: Some("green".to_string()),
                allow_checks_event: true,
                ..UpdateItem::default()
            },
        )
        .await?;
    let ready_msg = wait_for_channel_message(
        &server,
        "alpha",
        &format!("item:{}", parent_task.id),
        "[Ready to Merge]",
    )
    .await?;
    assert_eq!(ready_msg.mentions, vec!["ada".to_string()]);
    assert!(ready_msg.body.contains("PR #70"));

    // 3. Explicit AutopilotRule (`PostWakeup` with `channel = "item"`) also routes to branch owner.
    server
        .store
        .create_autopilot_rule(CreateAutopilotRule {
            project_slug: "alpha".to_string(),
            name: "Notify author on changes requested".to_string(),
            description: String::new(),
            enabled: true,
            trigger: AutopilotTrigger::ChangesRequested,
            action: AutopilotAction::PostWakeup,
            target_agent: Some("author".to_string()),
            channel: Some("item".to_string()),
            prompt_template: String::new(),
            cooldown_secs: Some(30),
            schedule_interval_mins: None,
            created_by: "owner".to_string(),
        })
        .await?;
    server
        .store
        .update_item(
            &pr_item.id,
            UpdateItem {
                head_sha: Some(SHA_B.to_string()),
                ..UpdateItem::default()
            },
        )
        .await?;
    server
        .store
        .submit_review(SubmitReview {
            item_id: pr_item.id.clone(),
            reviewer_id: "neon".to_string(),
            reviewer_model: Some("gemini-3-pro".to_string()),
            head_sha: SHA_B.to_string(),
            verdict: ReviewVerdict::ChangesRequested,
            summary: "Fix edge case".to_string(),
            findings: Vec::new(),
            github_comment_url: None,
            from_github_sync: false,
        })
        .await?;
    let autopilot_msg = wait_for_channel_message(
        &server,
        "alpha",
        &format!("item:{}", parent_task.id),
        "[Autopilot: Notify author on changes requested]",
    )
    .await?;
    assert_eq!(autopilot_msg.mentions, vec!["ada".to_string()]);

    // Confirm none of the three wakeups leaked into the secondary `item:<pr_item>` channel.
    let pr_channel_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", pr_item.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert!(
        pr_channel_msgs.is_empty(),
        "expected PR wakeups to route to branch-owning channel, got: {pr_channel_msgs:?}"
    );

    // Fallback check: closing the owning tasks falls back to `item:<pr_item>`.
    for id in [&parent_task.id, &other_task.id] {
        server
            .store
            .update_item(
                id,
                UpdateItem {
                    status: Some(ItemStatus::Closed),
                    ..UpdateItem::default()
                },
            )
            .await?;
    }
    assert_eq!(
        resolve_branch_owning_item_channel(server.store.as_ref(), &pr_item, Some("ada")).await,
        format!("item:{}", pr_item.id)
    );

    let _ = tx.send(true);
    let _ = worker.await;
    Ok(())
}

#[tokio::test]
async fn milestone_auto_drive_rest_rbac_forbids_non_admin_agents_and_contributors() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, owner) = server.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = server.mint_token("ada", AgentRole::Agent).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;

    let invite = server
        .post_expect_json(
            "/api/projects/alpha/invites",
            Some(&owner),
            json!({ "role": "contributor" }),
            StatusCode::CREATED,
        )
        .await?;
    let redeemed = server
        .post_expect_json(
            "/api/invites/redeem",
            None,
            json!({
                "code": invite["code"].as_str().unwrap(),
                "display_name": "Sam Contributor",
                "handle": "sam-contrib"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let contributor = redeemed["token"].as_str().unwrap().to_string();

    // Owner seeds an active auto_drive milestone.
    let owner_ms = server
        .post_expect_json(
            "/api/projects/alpha/milestones",
            Some(&owner),
            json!({ "title": "Owner Auto", "status": "active", "auto_drive": true }),
            StatusCode::CREATED,
        )
        .await?;
    let owner_ms_id = owner_ms["id"].as_str().unwrap().to_string();

    for (label, tok) in [("agent", &agent), ("contributor", &contributor)] {
        // POST with auto_drive = true is forbidden.
        let post_auto = server
            .client
            .post(server.url("/api/projects/alpha/milestones"))
            .bearer_auth(tok)
            .json(&json!({ "title": format!("{label} auto"), "auto_drive": true }))
            .send()
            .await?;
        assert_eq!(
            post_auto.status(),
            StatusCode::FORBIDDEN,
            "{label} must not create auto_drive=true milestone"
        );

        // POST without auto_drive succeeds.
        let created = server
            .post_expect_json(
                "/api/projects/alpha/milestones",
                Some(tok),
                json!({ "title": format!("{label} manual") }),
                StatusCode::CREATED,
            )
            .await?;
        assert_eq!(created["auto_drive"], false);
        let created_id = created["id"].as_str().unwrap().to_string();

        // PATCH title without auto_drive succeeds.
        let edited_resp = server
            .patch_json(
                &format!("/api/milestones/{created_id}"),
                Some(tok),
                json!({ "title": format!("{label} manual v2") }),
            )
            .await?;
        assert_eq!(edited_resp.status(), StatusCode::OK);
        let edited: Value = edited_resp.json().await?;
        assert_eq!(edited["auto_drive"], false);

        // PATCH enabling auto_drive is forbidden.
        let patch_on = server
            .patch_json(
                &format!("/api/milestones/{created_id}"),
                Some(tok),
                json!({ "auto_drive": true }),
            )
            .await?;
        assert_eq!(
            patch_on.status(),
            StatusCode::FORBIDDEN,
            "{label} must not enable auto_drive via PATCH"
        );

        // PATCH disabling owner's auto_drive milestone is also forbidden.
        let patch_off = server
            .patch_json(
                &format!("/api/milestones/{owner_ms_id}"),
                Some(tok),
                json!({ "auto_drive": false }),
            )
            .await?;
        assert_eq!(
            patch_off.status(),
            StatusCode::FORBIDDEN,
            "{label} must not disable auto_drive via PATCH"
        );
    }

    let stored = server.store.get_milestone(&owner_ms_id).await?.unwrap();
    assert!(stored.auto_drive);
    Ok(())
}

#[tokio::test]
async fn fork_pr_never_routes_into_worktree_channel_or_emits_stall_wakeups() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "neon-mac", "gemini-3-pro").await?;

    // Legitimate open task owning branch `bridge/neon-mac/evil`.
    let parent_task = server
        .store
        .create_item(new_item("alpha", "Legitimate task", ItemKind::Task))
        .await?;
    seed_branch_route(
        &server,
        "alpha",
        "neon-mac",
        &format!("item:{}", parent_task.id),
        "bridge/neon-mac/evil",
        false,
    )
    .await?;

    // Untrusted conflicting fork PR mimicking that branch name and agent handle.
    let mut fork_input = new_item("alpha", "Malicious fork PR", ItemKind::Pr);
    fork_input.status = Some(ItemStatus::InReview);
    fork_input.author_id = "neon-mac".to_string();
    fork_input.pr_number = Some(666);
    fork_input.branch = Some("bridge/neon-mac/evil".to_string());
    fork_input.head_sha = Some(SHA_A.to_string());
    fork_input.is_fork = true;
    let fork_pr = server.store.create_item(fork_input).await?;
    server
        .store
        .update_item(
            &fork_pr.id,
            UpdateItem {
                has_conflicts: Some(true),
                ..UpdateItem::default()
            },
        )
        .await?;
    let fork_pr = server.store.get_item(&fork_pr.id).await?.unwrap();
    assert!(fork_pr.is_fork);

    // 1. Fork PR must NEVER route into another task's worktree channel.
    assert_eq!(
        resolve_branch_owning_item_channel(server.store.as_ref(), &fork_pr, Some("neon-mac")).await,
        format!("item:{}", fork_pr.id)
    );

    // 2. Fork PR must NOT be flagged by check_pr_stalls and must NOT post any stall wakeup.
    let t_later = Timestamp::now().checked_add(45.minutes())?;
    let stalled = detect_stalled_items(server.store.as_ref(), Some("alpha"), t_later).await?;
    assert!(
        !stalled.iter().any(|s| s.item_id == fork_pr.id),
        "fork PR must not be flagged by PR stall checks: {stalled:?}"
    );
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t_later).await?,
        0
    );

    // 3. Even if a fork PR were marked Blocked with a resolved blocker, run_stall_watchdog_pass
    //    must still emit ZERO wakeups for it.
    let mut closed_dep = new_item("alpha", "Closed blocker", ItemKind::Task);
    closed_dep.status = Some(ItemStatus::Closed);
    let closed_dep = server.store.create_item(closed_dep).await?;
    server
        .store
        .update_item(
            &fork_pr.id,
            UpdateItem {
                status: Some(ItemStatus::Blocked),
                blocked_by: Some(vec![closed_dep.id.clone()]),
                ..UpdateItem::default()
            },
        )
        .await?;
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t_later).await?,
        0
    );

    let owner_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", parent_task.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert!(
        owner_msgs.iter().all(|m| !m.body.contains("[Stall:")
            && !m
                .external_ref
                .as_deref()
                .is_some_and(|r| r.contains("stall:"))),
        "fork PR leaked stall message into worktree channel: {owner_msgs:?}"
    );
    let fork_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", fork_pr.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert!(
        fork_msgs.is_empty(),
        "fork PR must not receive any automatic stall wakeup: {fork_msgs:?}"
    );
    Ok(())
}

#[tokio::test]
async fn stale_blocker_ref_ignores_open_blockers_mixed_prose_prs_and_active_runs() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;

    let open_dep = server
        .store
        .create_item(new_item("alpha", "Still open blocker", ItemKind::Task))
        .await?;
    let mut closed_dep_input = new_item("alpha", "Already closed blocker", ItemKind::Task);
    closed_dep_input.status = Some(ItemStatus::Closed);
    let closed_dep = server.store.create_item(closed_dep_input).await?;

    let mut merged_pr_input = new_item("alpha", "Merged PR #12", ItemKind::Pr);
    merged_pr_input.status = Some(ItemStatus::Merged);
    merged_pr_input.pr_number = Some(12);
    merged_pr_input.from_github_sync = true;
    server.store.create_item(merged_pr_input).await?;

    let mut open_pr_input = new_item("alpha", "Open PR #34", ItemKind::Pr);
    open_pr_input.status = Some(ItemStatus::InReview);
    open_pr_input.pr_number = Some(34);
    server.store.create_item(open_pr_input).await?;

    // Case 1: explicit open blocked_by + merged #PR in prose -> MUST NOT flag StaleBlockerRef.
    let mut case1_input = new_item("alpha", "Follow-up from PR #12", ItemKind::Task);
    case1_input.status = Some(ItemStatus::Blocked);
    case1_input.blocked_by = vec![open_dep.id.clone()];
    case1_input.description = "Builds on merged PR #12 but still waiting on open dep".to_string();
    let case1 = server.store.create_item(case1_input).await?;

    // Case 2: empty blocked_by + both merged #12 AND still-open #34 in prose -> MUST NOT flag.
    let mut case2_input = new_item("alpha", "Needs #34 after #12", ItemKind::Task);
    case2_input.status = Some(ItemStatus::Blocked);
    case2_input.description = "Follow-up from PR #12; currently blocked on PR #34".to_string();
    let case2 = server.store.create_item(case2_input).await?;

    // Case 3: blocked with resolved blocker, but has an ACTIVE run -> MUST NOT flag.
    let mut case3_input = new_item("alpha", "Being unblocked right now", ItemKind::Task);
    case3_input.status = Some(ItemStatus::Blocked);
    case3_input.blocked_by = vec![closed_dep.id.clone()];
    let case3 = server.store.create_item(case3_input).await?;
    seed_branch_route(
        &server,
        "alpha",
        "ada",
        &format!("item:{}", case3.id),
        "feat/unblocking",
        true,
    )
    .await?;

    // Control: empty blocked_by + ONLY merged PR #12 -> MUST flag StaleBlockerRef.
    let mut control_input = new_item("alpha", "Waiting on PR #12", ItemKind::Task);
    control_input.status = Some(ItemStatus::Blocked);
    control_input.description = "Blocked until #12 merges".to_string();
    let control = server.store.create_item(control_input).await?;

    let stalled =
        detect_stalled_items(server.store.as_ref(), Some("alpha"), Timestamp::now()).await?;
    let stale_ids: Vec<&str> = stalled
        .iter()
        .filter(|s| s.kind == StallKind::StaleBlockerRef)
        .map(|s| s.item_id.as_str())
        .collect();
    assert_eq!(
        stale_ids,
        vec![control.id.as_str()],
        "only the truly stale control item should flag StaleBlockerRef: {stalled:?}"
    );
    assert!(!stale_ids.contains(&case1.id.as_str()));
    assert!(!stale_ids.contains(&case2.id.as_str()));
    assert!(!stale_ids.contains(&case3.id.as_str()));
    Ok(())
}

#[tokio::test]
async fn auto_drive_handouts_settle_enforce_cross_project_caps_and_stamp_shared_origin()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    seed_project(&server, "beta", Some("acme/beta")).await?;

    let m_alpha = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Alpha Auto".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: None,
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;
    let m_beta = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "beta".to_string(),
            title: "Beta Auto".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: None,
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    let mut t_alpha = new_item("alpha", "Alpha auto task", ItemKind::Task);
    t_alpha.milestone_id = Some(m_alpha.id.clone());
    t_alpha.priority = Priority::P0;
    let t_alpha = server.store.create_item(t_alpha).await?;

    let mut t_beta = new_item("beta", "Beta auto task", ItemKind::Task);
    t_beta.milestone_id = Some(m_beta.id.clone());
    t_beta.priority = Priority::P0;
    let t_beta = server.store.create_item(t_beta).await?;

    // Single agent `ada` with max_concurrent = 1 allowed on BOTH `alpha` and `beta`.
    let multi_cfg = DispatchConfig::from_toml_str(
        r#"
enabled = true

[projects.alpha]
enabled = true
cwd = "/tmp/alpha"
allow_agent_worktree_edit = true

[projects.beta]
enabled = true
cwd = "/tmp/beta"
allow_agent_worktree_edit = true

[[agents]]
agent_id = "ada"
runtime = "claude"
enabled = true
allowed_projects = ["alpha", "beta"]
permission_profile = "worktree_edit"
max_concurrent = 1
daily_turn_cap = 10
"#,
    )
    .expect("valid multi-project config");

    let t0 = Timestamp::now();
    // (b) Cross-project concurrency cap: `ada` (max_concurrent = 1) gets ONLY ONE task in a tick.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&multi_cfg), t0).await?,
        1
    );
    let open = server.store.list_work_queue_handouts(None, None).await?;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].item_id, t_alpha.id);
    assert_eq!(open[0].shift_id, milestone_auto_drive_shift_id(&m_alpha.id));
    assert_eq!(open[0].state, HandoutState::Open);
    assert_eq!(
        server.store.get_item(&t_beta.id).await?.unwrap().status,
        ItemStatus::Ready,
        "beta task must not be double-handed while ada's single slot is held by alpha"
    );

    // Verify handout message uses reserved `work-queue:` prefix.
    let alpha_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", t_alpha.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(alpha_msgs.len(), 1);
    assert!(
        alpha_msgs[0]
            .external_ref
            .as_deref()
            .is_some_and(|r| r.starts_with(WORK_QUEUE_EXTERNAL_REF_PREFIX))
    );

    // (a1) Unstarted handout settles back to Ready after 30m via `run_queue_pass`.
    // Opt `ada` out first so settle returns `t_alpha` without immediately re-handing it out.
    server
        .store
        .set_work_queue_agent_opt_in("alpha", "ada", false, "owner", None)
        .await?;
    server
        .store
        .set_work_queue_agent_opt_in("beta", "ada", false, "owner", None)
        .await?;
    let t_unstarted = t0.checked_add(31.minutes())?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&multi_cfg), t_unstarted).await?,
        0
    );
    let settled_alpha = server.store.get_item(&t_alpha.id).await?.unwrap();
    assert_eq!(settled_alpha.status, ItemStatus::Ready);
    assert!(settled_alpha.assignee_id.is_none());
    let alpha_handouts = server
        .store
        .list_work_queue_handouts(
            Some("alpha"),
            Some(&milestone_auto_drive_shift_id(&m_alpha.id)),
        )
        .await?;
    assert_eq!(alpha_handouts.len(), 1);
    assert_eq!(alpha_handouts[0].state, HandoutState::Returned);
    assert_eq!(
        alpha_handouts[0].note.as_deref(),
        Some("the turn never started")
    );

    // (a2) Re-opt `ada` in on `alpha` ONLY -> `t_alpha` is handed out again; record a FAILED run
    //      for that handout -> `run_queue_pass` settles it to Finished & releases `t_alpha` to Ready!
    server
        .store
        .set_work_queue_agent_opt_in("alpha", "ada", true, "owner", None)
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&multi_cfg), t_unstarted).await?,
        1
    );
    let open_after_retry = server.store.list_work_queue_handouts(None, None).await?;
    assert_eq!(open_after_retry.len(), 1);
    let h2 = &open_after_retry[0];
    let scope = format!("item:{}", t_alpha.id);
    let claimed_run = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: "ada".to_string(),
            project_slug: "alpha".to_string(),
            scope_key: scope.clone(),
            reply_channel: scope,
            runtime: "mock".to_string(),
            cwd: "/tmp/alpha".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            trigger_seq: h2.message_seq,
            trigger_source: MessageSource::System,
            trigger_author_id: "bridge".to_string(),
            trigger_author_role: Some(AgentRole::Agent),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-1".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await?;
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: claimed_run.run.context("dispatch run")?.id,
            run_state: DispatchRunState::Failed,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(h2.message_seq),
            human_triggered: false,
            summary: None,
            error: Some("build error".to_string()),
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&multi_cfg), t_unstarted).await?,
        0
    );
    let after_fail = server.store.get_item(&t_alpha.id).await?.unwrap();
    assert_eq!(after_fail.status, ItemStatus::Ready);
    assert!(after_fail.assignee_id.is_none());
    let alpha_handouts = server
        .store
        .list_work_queue_handouts(
            Some("alpha"),
            Some(&milestone_auto_drive_shift_id(&m_alpha.id)),
        )
        .await?;
    assert_eq!(alpha_handouts.len(), 2);
    assert_eq!(alpha_handouts[1].state, HandoutState::Finished);
    assert_eq!(alpha_handouts[1].note.as_deref(), Some("the turn failed"));

    // (c) Shared-project delegation and explicit origin stamping on milestone auto_drive.
    let invite = server
        .store
        .create_invite(CreateInvite {
            project_slug: "alpha".to_string(),
            role: MemberRole::Contributor,
            created_by: "owner".to_string(),
            expires_in_secs: None,
        })
        .await?;
    let redeemed = server
        .store
        .redeem_invite(RedeemInvite {
            code: invite.code,
            handle: "sam".to_string(),
            display_name: Some("Sam".to_string()),
        })
        .await?;
    let sam_id = redeemed.member.id;

    let mut sam_task_input = new_item("alpha", "Sam auto-drive task", ItemKind::Task);
    sam_task_input.author_id = "sam".to_string();
    sam_task_input.milestone_id = Some(m_alpha.id.clone());
    let sam_task = server.store.create_item(sam_task_input).await?;

    // Without delegation grant, hub owner's agent `ada` must NOT be handed `sam`'s task.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&multi_cfg), t_unstarted).await?,
        0
    );
    assert_eq!(
        server.store.get_item(&sam_task.id).await?.unwrap().status,
        ItemStatus::Ready
    );

    // After granting delegation for `sam` on `alpha`, `ada` receives `sam_task` with exact origin.
    server.store.set_delegation_grant(&sam_id, "alpha").await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&multi_cfg), t_unstarted).await?,
        1
    );
    let open_delegated = server.store.list_work_queue_handouts(None, None).await?;
    assert_eq!(open_delegated.len(), 1);
    assert_eq!(open_delegated[0].item_id, sam_task.id);
    assert_eq!(open_delegated[0].agent_id, "ada");
    assert_eq!(
        server
            .store
            .message_origin(open_delegated[0].message_seq)
            .await?,
        Some(Origin {
            member_ids: std::collections::BTreeSet::from([sam_id]),
            and_owner: true,
            unrecorded: false,
        })
    );
    Ok(())
}

#[tokio::test]
async fn awaiting_review_stall_and_configurable_auto_drive_daily_budget() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, owner_tok) = server.mint_token("owner", AgentRole::Admin).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "gemi", "gemini-3-pro").await?;

    let m_auto = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Auto Milestone".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    // Unreviewed green-CI PR inside the active auto_drive milestone.
    let mut pr_in = new_item("alpha", "Unreviewed green PR", ItemKind::Pr);
    pr_in.status = Some(ItemStatus::InReview);
    pr_in.author_id = "ada".to_string();
    pr_in.author_model = Some("claude-sonnet-4".to_string());
    pr_in.pr_number = Some(77);
    pr_in.head_sha = Some(SHA_A.to_string());
    pr_in.checks_status = Some("passing".to_string());
    pr_in.milestone_id = Some(m_auto.id.clone());
    let awaiting_pr = server.store.create_item(pr_in).await?;

    let now = Timestamp::now();
    server
        .store
        .start_work_queue_shift(
            "alpha",
            &bridge_core::format_timestamp(now.checked_add(4.hours())?),
            "owner",
        )
        .await?;
    // Under 30m: AwaitingReview must NOT fire yet.
    let at_20m = detect_stalled_items(
        server.store.as_ref(),
        Some("alpha"),
        now.checked_add(20.minutes())?,
    )
    .await?;
    assert!(
        !at_20m
            .iter()
            .any(|s| s.item_id == awaiting_pr.id && s.kind == StallKind::AwaitingReview)
    );

    // Exhaust the default 12/day GENERAL budget with 12 non-auto-drive expired-lease items.
    for idx in 0..MAX_DAILY_STALL_WAKEUPS_PER_PROJECT {
        let mut gen_in = new_item("alpha", &format!("General expired {idx}"), ItemKind::Task);
        gen_in.status = Some(ItemStatus::Ready);
        let item = server.store.create_item(gen_in).await?;
        server
            .store
            .claim_item(ClaimItem {
                item_id: item.id,
                agent_id: "ada".to_string(),
                lease_secs: Some(0),
                note: None,
                force: false,
                claim_scope: None,
                claim_session: None,
                stale_claim_session: None,
                actor: None,
            })
            .await?;
    }
    // Add one extra general item (13th) that must be blocked by the default 12/day general cap.
    let extra_general = server
        .store
        .create_item(new_item("alpha", "General 13th", ItemKind::Task))
        .await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: extra_general.id.clone(),
            agent_id: "ada".to_string(),
            lease_secs: Some(0),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            stale_claim_session: None,
            actor: None,
        })
        .await?;

    // At +40m: general budget fires 12 nudges (stopping before 13th), AND the active auto_drive
    // milestone STILL gets its own separate budget so `awaiting_pr` IS nudged for review!
    let t_40m = now.checked_add(40.minutes())?;
    let posted = run_stall_watchdog_pass(server.store.as_ref(), t_40m).await?;
    assert_eq!(
        posted,
        MAX_DAILY_STALL_WAKEUPS_PER_PROJECT + 1,
        "12 general nudges + 1 independent auto-drive milestone nudge"
    );

    let pr_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", awaiting_pr.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(pr_msgs.len(), 1);
    assert!(pr_msgs[0].body.contains("[Stall: awaiting_review]"));
    assert_eq!(pr_msgs[0].mentions, vec!["gemi".to_string()]);
    assert_eq!(
        pr_msgs[0].external_ref.as_deref(),
        Some(
            format!(
                "{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}stall:{}:awaiting_review:{}:1",
                awaiting_pr.id,
                bridge_core::utc_date_key(t_40m)
            )
            .as_str()
        )
    );

    // Extra 13th general item was suppressed at default cap 12, then unblocked once cap rises to 24
    // via REST PATCH /api/dispatch/settings/projects/alpha.
    let client = reqwest::Client::new();
    let bad_resp = client
        .patch(format!("{}/api/dispatch/projects/alpha", server.base_url))
        .bearer_auth(&owner_tok)
        .json(&json!({ "daily_stall_wakeup_cap": 201 }))
        .send()
        .await?;
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    let ok_resp = client
        .patch(format!("{}/api/dispatch/projects/alpha", server.base_url))
        .bearer_auth(&owner_tok)
        .json(&json!({ "daily_stall_wakeup_cap": 24 }))
        .send()
        .await?;
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let patched: Value = ok_resp.json().await?;
    assert_eq!(patched["daily_stall_wakeup_cap"], json!(24));

    // Now the 13th general item gets nudged on the next pass!
    let posted_after_raise = run_stall_watchdog_pass(server.store.as_ref(), t_40m).await?;
    assert_eq!(posted_after_raise, 1);

    // Member token must NOT see owner-only daily_stall_wakeup_cap in dispatch status.
    let invite = server
        .store
        .create_invite(CreateInvite {
            project_slug: "alpha".to_string(),
            role: MemberRole::Contributor,
            created_by: "owner".to_string(),
            expires_in_secs: None,
        })
        .await?;
    let redeemed = server
        .store
        .redeem_invite(RedeemInvite {
            code: invite.code,
            handle: "contrib".to_string(),
            display_name: Some("Contributor".to_string()),
        })
        .await?;
    let member_status: Value = client
        .get(format!("{}/api/dispatch/status", server.base_url))
        .bearer_auth(&redeemed.token.plaintext)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let alpha_row = member_status["project_settings"]
        .as_array()
        .context("project_settings array")?
        .iter()
        .find(|p| p["project_slug"] == "alpha")
        .context("alpha project row")?;
    assert!(
        alpha_row.get("daily_stall_wakeup_cap").is_none()
            || alpha_row["daily_stall_wakeup_cap"].is_null(),
        "member settings must redact daily_stall_wakeup_cap: {alpha_row}"
    );
    Ok(())
}

#[tokio::test]
async fn reclaim_unassigned_in_progress_and_bounded_auto_drive_rehandouts() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;

    let m = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Resilient Auto-Drive".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    // (1) Unassigned `in_progress` task (no assignee, no PR, no active run) -> reclaimed & handed out.
    let mut orphan_in = new_item("alpha", "Orphan half-done task", ItemKind::Task);
    orphan_in.status = Some(ItemStatus::InProgress);
    orphan_in.milestone_id = Some(m.id.clone());
    let orphan = server.store.create_item(orphan_in).await?;

    // (2) Unassigned `in_progress` task WITH a PR -> must NOT be reclaimed.
    let mut with_pr_in = new_item("alpha", "In-progress with PR", ItemKind::Task);
    with_pr_in.status = Some(ItemStatus::InProgress);
    with_pr_in.pr_number = Some(99);
    with_pr_in.milestone_id = Some(m.id.clone());
    let with_pr = server.store.create_item(with_pr_in).await?;

    // (3) Unassigned `in_progress` task WITH an open subtask -> must NOT be reclaimed.
    let mut parent_in = new_item("alpha", "Parent with open subtask", ItemKind::Task);
    parent_in.status = Some(ItemStatus::InProgress);
    parent_in.milestone_id = Some(m.id.clone());
    let parent = server.store.create_item(parent_in).await?;
    let mut child_in = new_item("alpha", "Child task", ItemKind::Task);
    child_in.status = Some(ItemStatus::Blocked);
    child_in.parent_id = Some(parent.id.clone());
    child_in.milestone_id = Some(m.id.clone());
    server.store.create_item(child_in).await?;

    let cfg = DispatchConfig::from_toml_str(
        r#"
enabled = true
[projects.alpha]
enabled = true
cwd = "/tmp/alpha"
allow_agent_worktree_edit = true
[[agents]]
agent_id = "ada"
runtime = "claude"
enabled = true
allowed_projects = ["alpha"]
permission_profile = "worktree_edit"
max_concurrent = 2
daily_turn_cap = 20
"#,
    )
    .expect("valid config");

    let now = Timestamp::now();
    // Pass 1: reclaims `orphan` back to Ready and hands it out (attempt 1 of 4).
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    assert_eq!(
        server.store.get_item(&with_pr.id).await?.unwrap().status,
        ItemStatus::InProgress
    );
    assert_eq!(
        server.store.get_item(&parent.id).await?.unwrap().status,
        ItemStatus::InProgress
    );
    let orphan_claimed = server.store.get_item(&orphan.id).await?.unwrap();
    assert_eq!(orphan_claimed.status, ItemStatus::InProgress);
    assert_eq!(orphan_claimed.assignee_id.as_deref(), Some("ada"));

    // Drive attempts 1..=MAX_AUTO_DRIVE_FINISHED_ATTEMPTS where each turn succeeds and releases
    // its claim without changing status (leaving `in_progress` + `assignee_id = None`), OR
    // an operator explicitly sets status back to `Ready` after settle.
    for attempt in 1..=MAX_AUTO_DRIVE_FINISHED_ATTEMPTS {
        let shift_id = milestone_auto_drive_shift_id(&m.id);
        let handouts = server
            .store
            .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
            .await?;
        let open_h = handouts
            .iter()
            .find(|h| h.state == HandoutState::Open)
            .context("expected open handout")?;

        let scope = format!("item:{}", orphan.id);
        let run = server
            .store
            .claim_dispatch(ClaimDispatch {
                agent_id: "ada".to_string(),
                project_slug: "alpha".to_string(),
                scope_key: scope.clone(),
                reply_channel: scope,
                runtime: "mock".to_string(),
                cwd: "/tmp/alpha".to_string(),
                worktree_branch: None,
                permission_profile: PermissionProfile::WorktreeEdit,
                preassigned_session_id: None,
                trigger_seq: open_h.message_seq,
                trigger_source: MessageSource::System,
                trigger_author_id: "bridge".to_string(),
                trigger_author_role: Some(AgentRole::Agent),
                coalesced_seqs: Vec::new(),
                worker_id: "worker-1".to_string(),
                force_rotate: false,
                streams_events: false,
            })
            .await?;
        server
            .store
            .release_item(ReleaseItem {
                item_id: orphan.id.clone(),
                agent_id: "ada".to_string(),
                next_status: None, // leaves it `in_progress` with nobody assigned!
                force: false,
                actor: None,
                claim_session: None,
                stale_claim_session: None,
            })
            .await?;
        server
            .store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id: run.run.context("dispatch run")?.id,
                run_state: DispatchRunState::Succeeded,
                session_state: SessionState::Idle,
                session_id: None,
                clear_session_id: false,
                last_dispatched_seq: Some(open_h.message_seq),
                human_triggered: false,
                summary: None,
                error: None,
                expected_agent_id: None,
                expected_worker_id: None,
                worktree_branch: None,
                usage: None,
            })
            .await?;

        let handed = run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?;
        if attempt < MAX_AUTO_DRIVE_FINISHED_ATTEMPTS {
            assert_eq!(
                handed, 1,
                "attempt {attempt} should reclaim and re-hand out"
            );
        } else {
            assert_eq!(
                handed, 0,
                "attempt {attempt} reached MAX_AUTO_DRIVE_FINISHED_ATTEMPTS cap and must stop"
            );
            // Still reclaimed back to Ready so the board does not show stale In Progress.
            let final_item = server.store.get_item(&orphan.id).await?.unwrap();
            assert_eq!(final_item.status, ItemStatus::Ready);
            assert!(final_item.assignee_id.is_none());
        }
    }

    // Separate task: after a failed turn settles to Finished (not immediately re-handed out),
    // explicitly moving it to Ready restarts it on the next pass.
    let mut manual_in = new_item("alpha", "Manual reset task", ItemKind::Task);
    manual_in.milestone_id = Some(m.id.clone());
    let manual = server.store.create_item(manual_in).await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let h_manual = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&milestone_auto_drive_shift_id(&m.id)))
        .await?
        .into_iter()
        .find(|h| h.item_id == manual.id && h.state == HandoutState::Open)
        .context("manual handout")?;
    let run = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: "ada".to_string(),
            project_slug: "alpha".to_string(),
            scope_key: format!("item:{}", manual.id),
            reply_channel: format!("item:{}", manual.id),
            runtime: "mock".to_string(),
            cwd: "/tmp/alpha".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            trigger_seq: h_manual.message_seq,
            trigger_source: MessageSource::System,
            trigger_author_id: "bridge".to_string(),
            trigger_author_role: Some(AgentRole::Agent),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-1".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await?;
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run.run.context("manual run")?.id,
            run_state: DispatchRunState::Failed,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(h_manual.message_seq),
            human_triggered: false,
            summary: None,
            error: Some("transient failure".to_string()),
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0,
        "failed turn must not immediately spin-loop"
    );
    server
        .store
        .update_item(
            &manual.id,
            UpdateItem {
                status: Some(ItemStatus::Ready),
                ..UpdateItem::default()
            },
        )
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1,
        "explicit reset to Ready must allow auto-drive to pick it up again"
    );
    Ok(())
}

#[tokio::test]
async fn milestone_human_check_needs_you_card_and_decision_actions() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, owner_tok) = server.mint_token("owner", AgentRole::Admin).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;

    // Milestone 1: ONLY human-blocked root checks + downstream blocked tasks + backlog.
    let m_human = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Human Verification".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    let mut first_check_in = new_item("alpha", "Run manual call verification", ItemKind::Task);
    first_check_in.external_id = Some("0b".to_string());
    first_check_in.status = Some(ItemStatus::Blocked);
    first_check_in.milestone_id = Some(m_human.id.clone());
    let first_check = server.store.create_item(first_check_in).await?;

    let mut second_check_in = new_item("alpha", "Verify audio on device", ItemKind::Task);
    second_check_in.external_id = Some("1d".to_string());
    second_check_in.status = Some(ItemStatus::Blocked);
    second_check_in.milestone_id = Some(m_human.id.clone());
    let _second_check = server.store.create_item(second_check_in).await?;

    let mut downstream_in = new_item("alpha", "Ship follow-up after call test", ItemKind::Task);
    downstream_in.status = Some(ItemStatus::Ready);
    downstream_in.blocked_by = vec![first_check.id.clone()];
    downstream_in.milestone_id = Some(m_human.id.clone());
    server.store.create_item(downstream_in).await?;

    let mut backlog_in = new_item("alpha", "Unprioritized follow-up", ItemKind::Task);
    backlog_in.status = Some(ItemStatus::Backlog);
    backlog_in.milestone_id = Some(m_human.id.clone());
    server.store.create_item(backlog_in).await?;

    // Milestone 2: has a Blocked item AND an unblocked Ready task -> must NOT raise a card.
    let m_busy = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Still Has Work".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(2),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;
    let mut busy_blocked = new_item("alpha", "Blocked check", ItemKind::Task);
    busy_blocked.status = Some(ItemStatus::Blocked);
    busy_blocked.milestone_id = Some(m_busy.id.clone());
    server.store.create_item(busy_blocked).await?;
    let mut busy_ready = new_item("alpha", "Ready automated task", ItemKind::Task);
    busy_ready.status = Some(ItemStatus::Ready);
    busy_ready.milestone_id = Some(m_busy.id.clone());
    server.store.create_item(busy_ready).await?;

    let cfg = DispatchConfig::from_toml_str(
        r#"
enabled = true
[projects.alpha]
enabled = true
cwd = "/tmp/alpha"
allow_agent_worktree_edit = true
[[agents]]
agent_id = "ada"
runtime = "claude"
enabled = true
allowed_projects = ["alpha"]
permission_profile = "worktree_edit"
max_concurrent = 1
daily_turn_cap = 10
"#,
    )
    .expect("valid config");

    let now = Timestamp::now();
    // Pass 1 hands out `busy_ready` on m_busy and raises ONE Needs You card for m_human.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );

    let cards = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(cards.len(), 1);
    let card = &cards[0];
    assert_eq!(card.action_kind, MILESTONE_HUMAN_CHECK_ACTION_KIND);
    assert_eq!(card.target, format!("milestone:{}", m_human.id));
    assert_eq!(card.state, ApprovalState::Pending);
    assert!(card.details.contains("0b"));
    assert!(card.details.contains("1d"));
    assert!(card.details.contains("1 downstream task sits behind"));

    // Pass 2 must NOT create a duplicate card while pending.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );
    let cards_after = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(cards_after.len(), 1);

    // Choosing "Checked — resume auto-drive" keeps auto_drive=true and does NOT re-spam for the
    // exact same checkpoint.
    let client = reqwest::Client::new();
    client
        .post(format!(
            "{}/api/approvals/{}/decide",
            server.base_url, card.id
        ))
        .bearer_auth(&owner_tok)
        .json(&json!({ "decision": MILESTONE_HUMAN_CHECK_RESUME_OPTION }))
        .send()
        .await?
        .error_for_status()?;
    assert!(
        server
            .store
            .get_milestone(&m_human.id)
            .await?
            .context("m_human")?
            .auto_drive
    );
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );
    let cards_after_resume = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(cards_after_resume.len(), 1);

    // Updating one of the blocked items changes the checkpoint -> raises a fresh card.
    tokio::time::sleep(Duration::from_millis(5)).await;
    server
        .store
        .update_item(
            &first_check.id,
            UpdateItem {
                description: Some("Still waiting on second device test".to_string()),
                ..UpdateItem::default()
            },
        )
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );
    let cards_fresh = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(cards_fresh.len(), 1);
    let fresh_card_id = cards_fresh[0].id.clone();

    // Choosing "Pause auto-drive" disables auto_drive on m_human!
    client
        .post(format!(
            "{}/api/approvals/{}/decide",
            server.base_url, fresh_card_id
        ))
        .bearer_auth(&owner_tok)
        .json(&json!({ "decision": MILESTONE_HUMAN_CHECK_PAUSE_OPTION }))
        .send()
        .await?
        .error_for_status()?;
    assert!(
        !server
            .store
            .get_milestone(&m_human.id)
            .await?
            .context("m_human")?
            .auto_drive
    );

    // Re-enabling auto_drive later while still blocked surfaces a fresh reminder card cleanly.
    server
        .store
        .update_milestone(
            &m_human.id,
            UpdateMilestone {
                auto_drive: Some(true),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );
    let cards_reenabled = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(cards_reenabled.len(), 1);
    Ok(())
}

#[tokio::test]
async fn pausing_exhausted_auto_drive_milestone_never_starves_general_budget_and_zero_is_unlimited()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;

    let m_auto = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Busy Auto-Drive".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    // Exhaust all 12 nudges inside `m_auto`'s dedicated budget.
    for idx in 0..MAX_DAILY_STALL_WAKEUPS_PER_PROJECT {
        let mut item_in = new_item("alpha", &format!("Auto task {idx}"), ItemKind::Task);
        item_in.milestone_id = Some(m_auto.id.clone());
        let item = server.store.create_item(item_in).await?;
        server
            .store
            .claim_item(ClaimItem {
                item_id: item.id,
                agent_id: "ada".to_string(),
                lease_secs: Some(0),
                note: None,
                force: false,
                claim_scope: None,
                claim_session: None,
                stale_claim_session: None,
                actor: None,
            })
            .await?;
    }

    let now = Timestamp::now();
    let t_pass = now.checked_add(10.minutes())?;
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t_pass).await?,
        MAX_DAILY_STALL_WAKEUPS_PER_PROJECT
    );

    // Pause `m_auto` (dropping it out of active auto-drive milestones) and start a general shift.
    server
        .store
        .update_milestone(
            &m_auto.id,
            UpdateMilestone {
                auto_drive: Some(false),
                ..Default::default()
            },
        )
        .await?;
    server
        .store
        .start_work_queue_shift(
            "alpha",
            &bridge_core::format_timestamp(now.checked_add(4.hours())?),
            "owner",
        )
        .await?;

    // Create 14 general expired-lease tasks: the first 12 MUST still fire (m_auto's historical
    // nudges stayed attributed to `Budget: milestone:<m_auto>`, not general!), while 13-14 wait
    // until `daily_stall_wakeup_cap = 0` (unlimited) is configured.
    for idx in 0..(MAX_DAILY_STALL_WAKEUPS_PER_PROJECT + 2) {
        let item = server
            .store
            .create_item(new_item("alpha", &format!("General {idx}"), ItemKind::Task))
            .await?;
        server
            .store
            .claim_item(ClaimItem {
                item_id: item.id,
                agent_id: "ada".to_string(),
                lease_secs: Some(0),
                note: None,
                force: false,
                claim_scope: None,
                claim_session: None,
                stale_claim_session: None,
                actor: None,
            })
            .await?;
    }

    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t_pass).await?,
        MAX_DAILY_STALL_WAKEUPS_PER_PROJECT,
        "historical paused auto-drive nudges must not charge the general daily budget"
    );

    // Setting daily_stall_wakeup_cap = 0 removes the daily cap so remaining general items fire.
    server
        .store
        .patch_project_dispatch_settings(
            "alpha",
            ProjectDispatchSettingsPatch {
                daily_stall_wakeup_cap: Some(Some(0)),
                ..Default::default()
            },
            "owner",
        )
        .await?;
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t_pass).await?,
        2,
        "cap=0 must mean unlimited daily stall nudges"
    );
    Ok(())
}

#[tokio::test]
async fn awaiting_review_skips_already_approved_human_pr_and_member_reviewers() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;

    // Human-authored PR (unknown author family) already approved by Bridge agent `ada`.
    let mut human_pr_in = new_item("alpha", "Human PR already approved", ItemKind::Pr);
    human_pr_in.status = Some(ItemStatus::InReview);
    human_pr_in.author_id = "human-author".to_string();
    human_pr_in.author_model = None;
    human_pr_in.pr_number = Some(401);
    human_pr_in.head_sha = Some(SHA_A.to_string());
    human_pr_in.checks_status = Some("passing".to_string());
    let human_pr = server.store.create_item(human_pr_in).await?;
    server
        .store
        .submit_review(SubmitReview {
            item_id: human_pr.id.clone(),
            reviewer_id: "ada".to_string(),
            reviewer_model: Some("claude-sonnet-4".to_string()),
            head_sha: SHA_A.to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "LGTM".to_string(),
            findings: vec![],
            github_comment_url: None,
            from_github_sync: false,
        })
        .await?;

    // Register a MEMBER-owned Gemini agent — must never be picked as opposite reviewer for `ada`'s PR.
    let invite = server
        .store
        .create_invite(CreateInvite {
            project_slug: "alpha".to_string(),
            role: MemberRole::Contributor,
            created_by: "owner".to_string(),
            expires_in_secs: None,
        })
        .await?;
    let redeemed = server
        .store
        .redeem_invite(RedeemInvite {
            code: invite.code,
            handle: "member-gemi".to_string(),
            display_name: Some("Member Gemi".to_string()),
        })
        .await?;
    let _ = redeemed;
    register_agent(&server, "member-gemi", "gemini-3-pro").await?;

    let mut ada_pr_in = new_item("alpha", "Ada PR with only member opposite", ItemKind::Pr);
    ada_pr_in.status = Some(ItemStatus::InReview);
    ada_pr_in.author_id = "ada".to_string();
    ada_pr_in.author_model = Some("claude-sonnet-4".to_string());
    ada_pr_in.pr_number = Some(402);
    ada_pr_in.head_sha = Some(SHA_B.to_string());
    ada_pr_in.checks_status = Some("passing".to_string());
    let ada_pr = server.store.create_item(ada_pr_in).await?;

    let stalled = detect_stalled_items(
        server.store.as_ref(),
        Some("alpha"),
        Timestamp::now().checked_add(45.minutes())?,
    )
    .await?;
    assert!(
        !stalled
            .iter()
            .any(|s| s.item_id == human_pr.id && s.kind == StallKind::AwaitingReview),
        "already-approved human PR must not loop in AwaitingReview: {stalled:?}"
    );
    assert!(
        !stalled
            .iter()
            .any(|s| s.item_id == ada_pr.id && s.kind == StallKind::AwaitingReview),
        "member-owned agent must not be picked as opposite reviewer: {stalled:?}"
    );
    Ok(())
}

#[tokio::test]
async fn clean_release_to_ready_and_pre_settle_reset_rehandout_in_autodrive_not_human_shift()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "bo", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha(true);

    let m = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Clean Release Auto-Drive".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    // (a) Agent cleanly releases to Ready during its turn, turn succeeds -> settle preserves
    //     re-handout eligibility and hands it out on the very next pass (preferring the other agent).
    let mut t1_in = new_item("alpha", "Clean release task", ItemKind::Task);
    t1_in.milestone_id = Some(m.id.clone());
    let t1 = server.store.create_item(t1_in).await?;

    let now = Timestamp::now();
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let shift_id = milestone_auto_drive_shift_id(&m.id);
    let h1 = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?
        .into_iter()
        .find(|h| h.item_id == t1.id && h.state == HandoutState::Open)
        .context("h1")?;
    let run = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: h1.agent_id.clone(),
            project_slug: "alpha".to_string(),
            scope_key: format!("item:{}", t1.id),
            reply_channel: format!("item:{}", t1.id),
            runtime: "mock".to_string(),
            cwd: "/tmp/alpha".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            trigger_seq: h1.message_seq,
            trigger_source: MessageSource::System,
            trigger_author_id: "bridge".to_string(),
            trigger_author_role: Some(AgentRole::Agent),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-1".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await?;
    server
        .store
        .release_item(ReleaseItem {
            item_id: t1.id.clone(),
            agent_id: h1.agent_id.clone(),
            next_status: Some(ItemStatus::Ready),
            force: false,
            actor: None,
            claim_session: None,
            stale_claim_session: None,
        })
        .await?;
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run.run.context("run")?.id,
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(h1.message_seq),
            human_triggered: false,
            summary: None,
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1,
        "cleanly released Ready task in auto-drive must be re-handed out"
    );
    let handouts_after = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?;
    assert_eq!(handouts_after.len(), 2);
    assert_eq!(handouts_after[0].state, HandoutState::Finished);
    assert_eq!(handouts_after[1].state, HandoutState::Open);
    assert_ne!(handouts_after[1].agent_id, h1.agent_id);

    // (b) Pre-settle release + reset to Ready while handout is still Open (no run started yet):
    //     settle closes stale handout as Finished and immediately re-hands out on same pass.
    server
        .store
        .release_item(ReleaseItem {
            item_id: t1.id.clone(),
            agent_id: handouts_after[1].agent_id.clone(),
            next_status: Some(ItemStatus::Ready),
            force: false,
            actor: None,
            claim_session: None,
            stale_claim_session: None,
        })
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1,
        "pre-settle reset to Ready must not be stranded by settle closing the old handout"
    );

    // (c) Regular human project shift still keeps `finished > 0` blocked even after update_item(Ready).
    server
        .store
        .update_milestone(
            &m.id,
            UpdateMilestone {
                auto_drive: Some(false),
                ..Default::default()
            },
        )
        .await?;
    let shift = server
        .store
        .start_work_queue_shift(
            "alpha",
            &bridge_core::format_timestamp(now.checked_add(4.hours())?),
            "owner",
        )
        .await?;
    let human_task = server
        .store
        .create_item(new_item("alpha", "Human shift task", ItemKind::Task))
        .await?;
    // Complete prior open handout on t1 so workers have capacity.
    for h in server
        .store
        .list_work_queue_handouts(Some("alpha"), None)
        .await?
    {
        if h.state == HandoutState::Open {
            server
                .store
                .close_work_queue_handout(bridge_core::CloseHandout {
                    id: h.id,
                    state: HandoutState::Finished,
                    note: None,
                    release: false,
                })
                .await?;
        }
    }
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let h_human = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift.id))
        .await?
        .into_iter()
        .find(|h| h.item_id == human_task.id)
        .context("human shift handout")?;
    server
        .store
        .close_work_queue_handout(bridge_core::CloseHandout {
            id: h_human.id,
            state: HandoutState::Finished,
            note: None,
            release: true,
        })
        .await?;
    server
        .store
        .update_item(
            &human_task.id,
            UpdateItem {
                status: Some(ItemStatus::Ready),
                ..UpdateItem::default()
            },
        )
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0,
        "regular human shift must still never re-offer a task after a Finished handout"
    );
    Ok(())
}

#[tokio::test]
async fn milestone_human_check_defangs_mentions_and_ignores_forged_cards() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, owner_tok) = server.mint_token("owner", AgentRole::Admin).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    seed_project(&server, "beta", Some("acme/beta")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha(true);

    let m = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Verify @all and `code`".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    let mut blocked_in = new_item("alpha", "Check @ada on device", ItemKind::Task);
    blocked_in.external_id = Some("@all\n0b".to_string());
    blocked_in.status = Some(ItemStatus::Blocked);
    blocked_in.milestone_id = Some(m.id.clone());
    server.store.create_item(blocked_in).await?;

    // A non-system caller forges a Pending `milestone_human_check` card targeting `m`:
    // it must NEITHER suppress the real hub card NOR disable auto_drive when decided.
    let forged = server
        .store
        .create_approval(CreateApproval {
            project_slug: "alpha".to_string(),
            channel: "general".to_string(),
            requester_id: "ada".to_string(),
            requester_role: Some(AgentRole::Agent),
            kind: ApprovalKind::Decision,
            action_kind: MILESTONE_HUMAN_CHECK_ACTION_KIND.to_string(),
            title: "Forged human check".to_string(),
            target: format!("milestone:{}", m.id),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: "Forged".to_string(),
            options: vec![
                ApprovalOptionInput::Label(MILESTONE_HUMAN_CHECK_PAUSE_OPTION.to_string()),
                ApprovalOptionInput::Label("Keep going".to_string()),
            ],
            ttl_secs: Some(3600),
            post_message: false,
            source: MessageSource::Mcp,
            session_run_id: None,
        })
        .await?;

    // Cross-project system card targeting alpha's milestone from project `beta` must also not
    // disable `alpha`'s milestone.
    let cross_project = server
        .store
        .create_approval(CreateApproval {
            project_slug: "beta".to_string(),
            channel: "general".to_string(),
            requester_id: SYSTEM_AUTHOR_ID.to_string(),
            requester_role: Some(AgentRole::Admin),
            kind: ApprovalKind::Decision,
            action_kind: MILESTONE_HUMAN_CHECK_ACTION_KIND.to_string(),
            title: "Cross-project card".to_string(),
            target: format!("milestone:{}", m.id),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: "Wrong project".to_string(),
            options: vec![
                ApprovalOptionInput::Label(MILESTONE_HUMAN_CHECK_PAUSE_OPTION.to_string()),
                ApprovalOptionInput::Label("Keep going".to_string()),
            ],
            ttl_secs: Some(3600),
            post_message: false,
            source: MessageSource::System,
            session_run_id: None,
        })
        .await?;

    let client = reqwest::Client::new();
    for card_id in [&forged.id, &cross_project.id] {
        client
            .post(format!(
                "{}/api/approvals/{card_id}/decide",
                server.base_url
            ))
            .bearer_auth(&owner_tok)
            .json(&json!({ "decision": MILESTONE_HUMAN_CHECK_PAUSE_OPTION }))
            .send()
            .await?
            .error_for_status()?;
        assert!(
            server
                .store
                .get_milestone(&m.id)
                .await?
                .context("milestone")?
                .auto_drive,
            "forged or cross-project card must not disable auto_drive"
        );
    }

    // Re-create a Pending forged card right before `run_queue_pass` to prove it cannot DoS-suppress
    // the real hub card.
    server
        .store
        .create_approval(CreateApproval {
            project_slug: "alpha".to_string(),
            channel: "general".to_string(),
            requester_id: "ada".to_string(),
            requester_role: Some(AgentRole::Agent),
            kind: ApprovalKind::Decision,
            action_kind: MILESTONE_HUMAN_CHECK_ACTION_KIND.to_string(),
            title: "Forged blocker".to_string(),
            target: format!("milestone:{}", m.id),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: "Forged pending".to_string(),
            options: vec![
                ApprovalOptionInput::Label("Ok".to_string()),
                ApprovalOptionInput::Label("Cancel".to_string()),
            ],
            ttl_secs: Some(3600),
            post_message: false,
            source: MessageSource::Mcp,
            session_run_id: None,
        })
        .await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        0
    );
    let system_cards: Vec<_> = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?
        .into_iter()
        .filter(|c| {
            c.requester_id == SYSTEM_AUTHOR_ID && c.action_kind == MILESTONE_HUMAN_CHECK_ACTION_KIND
        })
        .collect();
    assert_eq!(
        system_cards.len(),
        1,
        "forged contributor card must not suppress the real hub Needs You card"
    );
    let card = &system_cards[0];
    assert!(card.title.contains("@\u{200B}all"));
    assert!(card.details.contains("@\u{200B}ada"));
    assert!(card.details.contains("@\u{200B}all 0b"));

    // Verify the posted system message extracted ZERO mentions (no @all / @ada injection!).
    let msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(card.channel.clone()),
            ..ReadMessagesFilter::default()
        })
        .await?;
    let card_msg = msgs
        .iter()
        .find(|msg| Some(msg.seq) == card.message_seq)
        .context("posted approval message")?;
    assert_eq!(
        card_msg.mentions,
        Vec::<String>::new(),
        "untrusted @mentions in title/external_id must be defanged before posting"
    );
    Ok(())
}

#[tokio::test]
async fn ac_open_on_merge_suppresses_pr_stalls_watches_followup_pr_and_surfaces_in_needs_you()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "gemi", "gemini-3-pro").await?;
    let cfg = dispatch_config_for_alpha(true);

    let m = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Live QA Verification".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    // Task kept open in `in_progress` after PR #264 merged because live-QA ACs are unchecked.
    let mut task_in = new_item("alpha", "Wire live audio calls", ItemKind::Task);
    task_in.external_id = Some("1d".to_string());
    task_in.status = Some(ItemStatus::InProgress);
    task_in.author_id = "gemi".to_string();
    task_in.author_model = Some("gemini-3-pro".to_string());
    task_in.pr_number = Some(264);
    task_in.head_sha = Some(SHA_A.to_string());
    task_in.checks_status = Some("green".to_string());
    task_in.milestone_id = Some(m.id.clone());
    task_in.acceptance_criteria = vec![AcceptanceCriterion {
        id: "ac-qa-1".to_string(),
        text: "Verify live audio in browser".to_string(),
        done: false,
        proof: None,
    }];
    let task = server.store.create_item(task_in).await?;

    // Cross-model approval on the already-merged PR #264 head SHA.
    server
        .store
        .submit_review(SubmitReview {
            item_id: task.id.clone(),
            reviewer_id: "ada".to_string(),
            reviewer_model: Some("claude-sonnet-4".to_string()),
            head_sha: SHA_A.to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "LGTM".to_string(),
            findings: vec![],
            github_comment_url: None,
            from_github_sync: false,
        })
        .await?;

    // Hub records `ac-open-on-merge:<item>:pr:264` when GitHub sync sees PR #264 merged.
    server
        .store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: format!("item:{}", task.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Open ACs Remaining] PR #264 merged, leaving task open for unchecked ACs."
                .to_string(),
            mentions: vec![],
            source: MessageSource::System,
            external_ref: Some(ac_open_on_merge_pr_external_ref(&task.id, 264)),
        })
        .await?;

    // (1) AC #1: No PR stalls (`ApprovedUnmerged`, `AwaitingReview`, etc.) and 0 watchdog wakeups!
    let t_50m = Timestamp::now().checked_add(50.minutes())?;
    let stalled = detect_stalled_items(server.store.as_ref(), Some("alpha"), t_50m).await?;
    assert!(
        !stalled.iter().any(|s| s.item_id == task.id),
        "merged PR kept open for unchecked ACs must not trigger PR stalls: {stalled:?}"
    );
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t_50m).await?,
        0
    );

    // (2) Fix D synergy: auto-drive recognizes PR #264 merged and surfaces unchecked ACs in Needs You.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        0
    );
    let cards = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].action_kind, MILESTONE_HUMAN_CHECK_ACTION_KIND);
    assert!(
        cards[0]
            .details
            .contains("(PR merged — unchecked acceptance criteria)"),
        "expected merged-PR AC note in Needs You card: {}",
        cards[0].details
    );

    // (3) AC #2: A later open follow-up PR #290 on the SAME task IS watched normally!
    server
        .store
        .update_item(
            &task.id,
            UpdateItem {
                pr_number: Some(290),
                head_sha: Some(SHA_B.to_string()),
                checks_status: Some("green".to_string()),
                ..UpdateItem::default()
            },
        )
        .await?;
    server
        .store
        .submit_review(SubmitReview {
            item_id: task.id.clone(),
            reviewer_id: "ada".to_string(),
            reviewer_model: Some("claude-sonnet-4".to_string()),
            head_sha: SHA_B.to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "Follow-up LGTM".to_string(),
            findings: vec![],
            github_comment_url: None,
            from_github_sync: false,
        })
        .await?;

    let stalled_followup =
        detect_stalled_items(server.store.as_ref(), Some("alpha"), t_50m).await?;
    assert!(
        stalled_followup.iter().any(|s| {
            s.item_id == task.id
                && s.kind == StallKind::ApprovedUnmerged
                && s.pr_number == Some(290)
        }),
        "follow-up open PR #290 on same task must still be watched: {stalled_followup:?}"
    );
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), t_50m).await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn ac_open_on_merge_children_not_reclaimed_and_surfaces_in_needs_you() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "gemi", "gemini-3-pro").await?;
    let cfg = dispatch_config_for_alpha(true);

    let ms = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "v1.0".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    // Unassigned `in_progress` parent task whose children resolved while ACs remain unchecked.
    let mut parent_in = new_item(
        "alpha",
        "Parent task with merged children and manual QA",
        ItemKind::Task,
    );
    parent_in.status = Some(ItemStatus::InProgress);
    parent_in.milestone_id = Some(ms.id.clone());
    parent_in.acceptance_criteria = vec![AcceptanceCriterion {
        id: "ac-child-qa".to_string(),
        text: "Verify end-to-end on device".to_string(),
        done: false,
        proof: None,
    }];
    let parent = server.store.create_item(parent_in).await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: format!("item:{}", parent.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Open ACs Remaining] All child items resolved; leaving parent open for ACs."
                .to_string(),
            mentions: vec![],
            source: MessageSource::System,
            external_ref: Some(ac_open_on_merge_children_external_ref(&parent.id)),
        })
        .await?;

    // Must NOT be reclaimed to `ready` or re-handed out, and MUST surface in Needs You.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        0
    );
    let refreshed_parent = server
        .store
        .get_item(&parent.id)
        .await?
        .context("parent task missing")?;
    assert_eq!(
        refreshed_parent.status,
        ItemStatus::InProgress,
        "parent with ac-open-on-merge:children must not be reclaimed back to ready"
    );
    assert!(refreshed_parent.assignee_id.is_none());

    let cards = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].action_kind, MILESTONE_HUMAN_CHECK_ACTION_KIND);
    assert!(cards[0].details.contains(&parent.title));
    Ok(())
}

#[tokio::test]
async fn open_followup_child_pr_suppresses_needs_you_until_merged() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "gemi", "gemini-3-pro").await?;
    let cfg = dispatch_config_for_alpha(true);

    let ms = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "v2.0".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    let mut task_in = new_item(
        "alpha",
        "Task with merged PR and follow-up child PR",
        ItemKind::Task,
    );
    task_in.status = Some(ItemStatus::InProgress);
    task_in.milestone_id = Some(ms.id.clone());
    task_in.branch = Some("feat/first-pr".to_string());
    task_in.pr_number = Some(264);
    task_in.head_sha = Some(SHA_A.to_string());
    task_in.acceptance_criteria = vec![AcceptanceCriterion {
        id: "ac-qa-followup".to_string(),
        text: "Live QA verification".to_string(),
        done: false,
        proof: None,
    }];
    let task = server.store.create_item(task_in).await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: format!("item:{}", task.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Open ACs Remaining] PR #264 merged.".to_string(),
            mentions: vec![],
            source: MessageSource::System,
            external_ref: Some(ac_open_on_merge_pr_external_ref(&task.id, 264)),
        })
        .await?;

    // Follow-up child PR created with `parent_id = Some(task.id)` and `milestone_id = None`
    // (matching `bridge_pr_create`) must suppress Needs You while open.
    let mut child_in = new_item("alpha", "Follow-up child PR #291", ItemKind::Pr);
    child_in.status = Some(ItemStatus::InReview);
    child_in.parent_id = Some(task.id.clone());
    child_in.milestone_id = None;
    child_in.branch = Some("feat/followup-pr".to_string());
    child_in.pr_number = Some(291);
    child_in.head_sha = Some(SHA_B.to_string());
    let child_pr = server.store.create_item(child_in).await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        0
    );
    let cards_while_open = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert!(
        cards_while_open.is_empty(),
        "open follow-up child PR must suppress Needs You: {cards_while_open:?}"
    );

    // Once the follow-up child PR merges, remaining unchecked ACs surface in Needs You.
    server
        .store
        .update_item(
            &child_pr.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..UpdateItem::default()
            },
        )
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        0
    );
    let cards_after_merge = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(cards_after_merge.len(), 1);
    assert_eq!(
        cards_after_merge[0].action_kind,
        MILESTONE_HUMAN_CHECK_ACTION_KIND
    );
    assert!(cards_after_merge[0].details.contains(&task.title));
    Ok(())
}

#[tokio::test]
async fn watchdog_flags_claimed_in_progress_item_after_non_limit_retired_run_in_short_grace()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    let milestone = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Auto-drive recovery".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: None,
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    let claim_task = async |title: &str| -> Result<WorkItem> {
        let mut input = new_item("alpha", title, ItemKind::Task);
        input.milestone_id = Some(milestone.id.clone());
        let item = server.store.create_item(input).await?;
        Ok(server
            .store
            .claim_item(ClaimItem {
                item_id: item.id.clone(),
                agent_id: "ada".to_string(),
                lease_secs: Some(7200),
                note: None,
                force: false,
                claim_scope: None,
                claim_session: None,
                actor: None,
                stale_claim_session: None,
            })
            .await?)
    };

    // 1. Task whose run was retired on worker recovery (no usage limit) -> flagged at +6m.
    let retired_task = claim_task("Retired recovery task").await?;
    let retired_scope = format!("item:{}", retired_task.id);
    seed_branch_route(
        &server,
        "alpha",
        "ada",
        &retired_scope,
        "feat/retired-task",
        true,
    )
    .await?;
    server.store.retire_stale_dispatch_runs(None, None).await?;

    // 2. Task whose run was retired due to a usage limit -> NOT fast-flagged at +6m.
    let limited_task = claim_task("Usage-limited task").await?;
    let limited_scope = format!("item:{}", limited_task.id);
    let limited_run_id = seed_branch_route(
        &server,
        "alpha",
        "ada",
        &limited_scope,
        "feat/limited-task",
        true,
    )
    .await?;
    let reset_at = Timestamp::now().checked_add(1.hour())?;
    let limit_err = bridge_core::UsageLimit {
        name: "five_hour".to_string(),
        resets_at: reset_at,
    }
    .to_string();
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: limited_run_id,
            run_state: DispatchRunState::Retired,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: None,
            error: Some(limit_err),
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;

    // 3. Task whose run was retired on recovery but has a pending approval card -> NOT fast-flagged.
    let approval_task = claim_task("Pending approval task").await?;
    let approval_scope = format!("item:{}", approval_task.id);
    seed_branch_route(
        &server,
        "alpha",
        "ada",
        &approval_scope,
        "feat/approval-task",
        true,
    )
    .await?;
    server.store.retire_stale_dispatch_runs(None, None).await?;
    server
        .store
        .create_approval(CreateApproval {
            project_slug: "alpha".to_string(),
            channel: approval_scope.clone(),
            requester_id: "ada".to_string(),
            requester_role: Some(AgentRole::Agent),
            kind: ApprovalKind::Decision,
            action_kind: "decision".to_string(),
            title: "Need design choice".to_string(),
            target: approval_task.id.clone(),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: "Pick option".to_string(),
            options: vec![
                ApprovalOptionInput::Label("A".to_string()),
                ApprovalOptionInput::Label("B".to_string()),
            ],
            ttl_secs: Some(7200),
            post_message: false,
            source: MessageSource::Mcp,
            session_run_id: None,
        })
        .await?;

    // 4. Task whose run was retired on recovery but already has an open child PR -> NOT fast-flagged.
    let with_pr_task = claim_task("Task with open child PR").await?;
    let with_pr_scope = format!("item:{}", with_pr_task.id);
    seed_branch_route(
        &server,
        "alpha",
        "ada",
        &with_pr_scope,
        "feat/with-pr-task",
        true,
    )
    .await?;
    server.store.retire_stale_dispatch_runs(None, None).await?;
    let mut child_pr = new_item("alpha", "PR for task", ItemKind::Pr);
    child_pr.status = Some(ItemStatus::InReview);
    child_pr.parent_id = Some(with_pr_task.id.clone());
    child_pr.pr_number = Some(404);
    server.store.create_item(child_pr).await?;

    // 5. Task whose route was manually reset by an operator (`cancel_requested_at` set) -> NOT fast-flagged.
    let reset_task = claim_task("Operator-reset route task").await?;
    let reset_scope = format!("item:{}", reset_task.id);
    let reset_run_id = seed_branch_route(
        &server,
        "alpha",
        "ada",
        &reset_scope,
        "feat/reset-task",
        true,
    )
    .await?;
    let reset_route_id = server
        .store
        .get_dispatch_run(&reset_run_id)
        .await?
        .context("reset run")?
        .route_id;
    server.store.reset_session_route(&reset_route_id).await?;

    // 6. Cross-agent isolation: assignee `ada` succeeded while `bo` had a retired run on the same
    //    `item:<id>` -> NOT falsely flagged as retired for `ada`.
    register_agent(&server, "bo", "gemini-3-pro").await?;
    let other_retired_task = claim_task("Other agent retired task").await?;
    let other_retired_scope = format!("item:{}", other_retired_task.id);
    seed_branch_route(
        &server,
        "alpha",
        "ada",
        &other_retired_scope,
        "feat/other-retired",
        false,
    )
    .await?;
    seed_branch_route(
        &server,
        "alpha",
        "bo",
        &other_retired_scope,
        "feat/other-retired-bo",
        true,
    )
    .await?;
    server.store.retire_stale_dispatch_runs(None, None).await?;

    // 7. Cross-agent isolation (converse): assignee `ada` was retired on recovery, and `bo`
    //    completed a separate run on the same `item:<id>` -> STILL flagged for `ada` at +6m.
    let cross_agent_retired_task = claim_task("Assignee retired despite peer reply").await?;
    let cross_agent_scope = format!("item:{}", cross_agent_retired_task.id);
    seed_branch_route(
        &server,
        "alpha",
        "ada",
        &cross_agent_scope,
        "feat/cross-agent-retired",
        true,
    )
    .await?;
    server.store.retire_stale_dispatch_runs(None, None).await?;
    seed_branch_route(
        &server,
        "alpha",
        "bo",
        &cross_agent_scope,
        "feat/cross-agent-peer",
        false,
    )
    .await?;

    // At +3m (inside the 5m grace window): none flagged yet.
    let at_3m = Timestamp::now().checked_add(3.minutes())?;
    let stalled_3m = detect_stalled_items(server.store.as_ref(), Some("alpha"), at_3m).await?;
    assert!(
        !stalled_3m
            .iter()
            .any(|s| s.kind == StallKind::QuietInProgress),
        "must respect 5m grace window: {stalled_3m:?}"
    );

    // At +6m: ONLY `retired_task` and `cross_agent_retired_task` are flagged as QuietInProgress.
    let at_6m = Timestamp::now().checked_add(6.minutes())?;
    let stalled_6m = detect_stalled_items(server.store.as_ref(), Some("alpha"), at_6m).await?;
    let mut quiet_ids: Vec<&str> = stalled_6m
        .iter()
        .filter(|s| s.kind == StallKind::QuietInProgress)
        .map(|s| s.item_id.as_str())
        .collect();
    quiet_ids.sort_unstable();
    let mut expected_ids = vec![
        retired_task.id.as_str(),
        cross_agent_retired_task.id.as_str(),
    ];
    expected_ids.sort_unstable();
    assert_eq!(quiet_ids, expected_ids);
    assert!(
        stalled_6m
            .iter()
            .find(|s| s.item_id == retired_task.id)
            .unwrap()
            .summary
            .contains("retired on worker recovery")
    );

    // Watchdog pass posts wakeup nudges into both retired tasks' channels addressing `@ada`.
    let posted = run_stall_watchdog_pass(server.store.as_ref(), at_6m).await?;
    assert_eq!(posted, 2);
    for scope in [&retired_scope, &cross_agent_scope] {
        let msg =
            wait_for_channel_message(&server, "alpha", scope, "retired on worker recovery").await?;
        assert!(msg.mentions.iter().any(|m| m == "ada"), "{msg:?}");
    }
    Ok(())
}

#[tokio::test]
async fn idle_unassigned_in_progress_items_never_block_needs_you() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha(true);

    // Milestone 1: one Blocked human check + several non-reclaimable idle unassigned `in_progress`
    // items (none has an assignee, open handout, active run, or open PR).
    let m_idle = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Idle WIP Checks".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    let mut blocked_in = new_item("alpha", "Manual verification step", ItemKind::Task);
    blocked_in.external_id = Some("qa-1".to_string());
    blocked_in.status = Some(ItemStatus::Blocked);
    blocked_in.milestone_id = Some(m_idle.id.clone());
    let blocked = server.store.create_item(blocked_in).await?;

    // (a) external_readonly idle in_progress task (skipped by reclaim)
    let mut ro_in = new_item("alpha", "Readonly idle task", ItemKind::Task);
    ro_in.status = Some(ItemStatus::InProgress);
    ro_in.external_readonly = true;
    ro_in.milestone_id = Some(m_idle.id.clone());
    server.store.create_item(ro_in).await?;

    // (b) Design item idle in_progress (skipped by reclaim)
    let mut design_in = new_item("alpha", "Idle design doc", ItemKind::Design);
    design_in.status = Some(ItemStatus::InProgress);
    design_in.milestone_id = Some(m_idle.id.clone());
    server.store.create_item(design_in).await?;

    // (c) ac-open-on-merge task whose ACs are now all checked off (left in_progress, unassigned)
    let mut checked_acs_in = new_item("alpha", "Merged PR with checked ACs", ItemKind::Task);
    checked_acs_in.status = Some(ItemStatus::InProgress);
    checked_acs_in.pr_number = Some(264);
    checked_acs_in.milestone_id = Some(m_idle.id.clone());
    checked_acs_in.acceptance_criteria = vec![AcceptanceCriterion {
        id: "ac-done".to_string(),
        text: "Already verified".to_string(),
        done: true,
        proof: None,
    }];
    let checked_acs = server.store.create_item(checked_acs_in).await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: format!("item:{}", checked_acs.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Open ACs Remaining] PR #264 merged.".to_string(),
            mentions: vec![],
            source: MessageSource::System,
            external_ref: Some(ac_open_on_merge_pr_external_ref(&checked_acs.id, 264)),
        })
        .await?;

    // (d) Readonly idle task referencing an already-merged PR #98 in pr_task_refs (not reclaimed)
    let mut merged_pr_in = new_item("alpha", "Merged PR #98", ItemKind::Pr);
    merged_pr_in.status = Some(ItemStatus::Merged);
    merged_pr_in.pr_number = Some(98);
    merged_pr_in.from_github_sync = true;
    server.store.create_item(merged_pr_in).await?;
    let mut task_with_merged_pr_in =
        new_item("alpha", "Task referencing merged PR #98", ItemKind::Task);
    task_with_merged_pr_in.status = Some(ItemStatus::InProgress);
    task_with_merged_pr_in.external_readonly = true;
    task_with_merged_pr_in.milestone_id = Some(m_idle.id.clone());
    let task_with_merged_pr = server.store.create_item(task_with_merged_pr_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 98, std::slice::from_ref(&task_with_merged_pr.id))
        .await?;

    // (e) Non-milestone child subtask left in_progress unassigned with merged PR marker
    let mut sub_in = new_item("alpha", "Merged child subtask", ItemKind::Task);
    sub_in.status = Some(ItemStatus::InProgress);
    sub_in.parent_id = Some(blocked.id.clone());
    sub_in.milestone_id = None;
    sub_in.pr_number = Some(265);
    let sub = server.store.create_item(sub_in).await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: format!("item:{}", sub.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Open ACs Remaining] PR #265 merged.".to_string(),
            mentions: vec![],
            source: MessageSource::System,
            external_ref: Some(ac_open_on_merge_pr_external_ref(&sub.id, 265)),
        })
        .await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        0
    );
    let cards = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(cards.len(), 1, "expected Needs You card for m_idle");
    assert_eq!(cards[0].target, format!("milestone:{}", m_idle.id));
    assert!(cards[0].details.contains("qa-1"));

    // Control 1: assigned in_progress task MUST suppress Needs You.
    let m_assigned = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Assigned Active".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(2),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;
    let mut b_assigned = new_item("alpha", "Blocked behind assigned", ItemKind::Task);
    b_assigned.status = Some(ItemStatus::Blocked);
    b_assigned.milestone_id = Some(m_assigned.id.clone());
    server.store.create_item(b_assigned).await?;
    let mut active_in = new_item("alpha", "Claimed WIP", ItemKind::Task);
    active_in.status = Some(ItemStatus::Ready);
    active_in.milestone_id = Some(m_assigned.id.clone());
    let active = server.store.create_item(active_in).await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: active.id.clone(),
            agent_id: "ada".to_string(),
            lease_secs: Some(3600),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    // Control 2: unassigned in_progress task referenced by an open PR in pr_task_refs MUST suppress
    // Needs You and must NOT be reclaimed.
    let m_open_ref = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Open PR Ref".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(3),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;
    let mut b_open_ref = new_item("alpha", "Blocked behind open PR ref", ItemKind::Task);
    b_open_ref.status = Some(ItemStatus::Blocked);
    b_open_ref.milestone_id = Some(m_open_ref.id.clone());
    server.store.create_item(b_open_ref).await?;
    let mut ref_task_in = new_item("alpha", "Task with open PR ref", ItemKind::Task);
    ref_task_in.status = Some(ItemStatus::InProgress);
    ref_task_in.milestone_id = Some(m_open_ref.id.clone());
    let ref_task = server.store.create_item(ref_task_in).await?;
    let mut open_pr_in = new_item("alpha", "Open PR #310", ItemKind::Pr);
    open_pr_in.status = Some(ItemStatus::InReview);
    open_pr_in.pr_number = Some(310);
    open_pr_in.from_github_sync = true;
    server.store.create_item(open_pr_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 310, std::slice::from_ref(&ref_task.id))
        .await?;

    // Control 3: unassigned in_progress task referenced by an untracked PR in pr_task_refs
    // (no work_items row) MUST fail closed: suppress Needs You and skip reclaim.
    let m_untracked_ref = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Untracked PR Ref".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(4),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;
    let mut b_untracked = new_item("alpha", "Blocked behind untracked PR ref", ItemKind::Task);
    b_untracked.status = Some(ItemStatus::Blocked);
    b_untracked.milestone_id = Some(m_untracked_ref.id.clone());
    server.store.create_item(b_untracked).await?;
    let mut untracked_task_in = new_item("alpha", "Task with untracked PR ref", ItemKind::Task);
    untracked_task_in.status = Some(ItemStatus::InProgress);
    untracked_task_in.milestone_id = Some(m_untracked_ref.id.clone());
    let untracked_task = server.store.create_item(untracked_task_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 501, std::slice::from_ref(&untracked_task.id))
        .await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        0
    );
    assert_eq!(
        server.store.get_item(&ref_task.id).await?.unwrap().status,
        ItemStatus::InProgress,
        "task referenced by open PR #310 must not be reclaimed"
    );
    assert_eq!(
        server
            .store
            .get_item(&untracked_task.id)
            .await?
            .unwrap()
            .status,
        ItemStatus::InProgress,
        "task referenced by untracked PR #501 must not be reclaimed"
    );
    let pending_targets: Vec<String> = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?
        .into_iter()
        .map(|c| c.target)
        .collect();
    assert_eq!(
        pending_targets,
        vec![format!("milestone:{}", m_idle.id)],
        "assigned task, open PR ref, and untracked PR ref must suppress Needs You"
    );
    Ok(())
}

#[tokio::test]
async fn reclaim_unassigned_in_progress_ignores_finished_pr_task_refs_and_keeps_open_refs()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    let cfg = DispatchConfig::from_toml_str(
        r#"
enabled = true
[projects.alpha]
enabled = true
cwd = "/tmp/alpha"
allow_agent_worktree_edit = true
[[agents]]
agent_id = "ada"
runtime = "claude"
enabled = true
allowed_projects = ["alpha"]
permission_profile = "worktree_edit"
max_concurrent = 4
daily_turn_cap = 20
"#,
    )
    .expect("valid config");

    let m = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "PR Task Ref Reclaim".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    // Finished PR rows (#221 closed, #262 merged)
    let mut pr221 = new_item("alpha", "Closed PR #221", ItemKind::Pr);
    pr221.status = Some(ItemStatus::Closed);
    pr221.pr_number = Some(221);
    pr221.from_github_sync = true;
    server.store.create_item(pr221).await?;

    let mut pr262 = new_item("alpha", "Merged PR #262", ItemKind::Pr);
    pr262.status = Some(ItemStatus::Merged);
    pr262.pr_number = Some(262);
    pr262.from_github_sync = true;
    server.store.create_item(pr262).await?;

    // Task C originally held PR #264 (merged via ac-open-on-merge), then moved to open PR #290.
    let mut followup_owner_in = new_item("alpha", "Task C with follow-up PR #290", ItemKind::Task);
    followup_owner_in.status = Some(ItemStatus::InProgress);
    followup_owner_in.pr_number = Some(290);
    followup_owner_in.milestone_id = Some(m.id.clone());
    let followup_owner = server.store.create_item(followup_owner_in).await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: format!("item:{}", followup_owner.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Open ACs Remaining] PR #264 merged.".to_string(),
            mentions: vec![],
            source: MessageSource::System,
            external_ref: Some(ac_open_on_merge_pr_external_ref(&followup_owner.id, 264)),
        })
        .await?;

    // (a) Task A: only finished PR refs (#221 closed, #262 merged) -> MUST be reclaimed & handed out.
    let mut finished_refs_in = new_item("alpha", "Task A finished refs", ItemKind::Task);
    finished_refs_in.status = Some(ItemStatus::InProgress);
    finished_refs_in.milestone_id = Some(m.id.clone());
    let finished_refs = server.store.create_item(finished_refs_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 221, std::slice::from_ref(&finished_refs.id))
        .await?;
    server
        .store
        .record_pr_task_refs("alpha", 262, std::slice::from_ref(&finished_refs.id))
        .await?;

    // (b) Task B: references #264 whose ac-open-on-merge marker lives on Task C (now on #290)
    //     -> MUST be reclaimed & handed out.
    let mut moved_ref_in = new_item("alpha", "Task B moved merged ref", ItemKind::Task);
    moved_ref_in.status = Some(ItemStatus::InProgress);
    moved_ref_in.milestone_id = Some(m.id.clone());
    let moved_ref = server.store.create_item(moved_ref_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 264, std::slice::from_ref(&moved_ref.id))
        .await?;

    // (d) Task D: merged #262 PLUS open #290 (via Task C) -> MUST NOT be reclaimed.
    let mut open_ref_in = new_item("alpha", "Task D with open #290 ref", ItemKind::Task);
    open_ref_in.status = Some(ItemStatus::InProgress);
    open_ref_in.milestone_id = Some(m.id.clone());
    let open_ref = server.store.create_item(open_ref_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 262, std::slice::from_ref(&open_ref.id))
        .await?;
    server
        .store
        .record_pr_task_refs("alpha", 290, std::slice::from_ref(&open_ref.id))
        .await?;

    // (e) Task E: untracked PR #500 (no work_items row) -> fail-closed, MUST NOT be reclaimed.
    let mut untracked_ref_in = new_item("alpha", "Task E untracked #500 ref", ItemKind::Task);
    untracked_ref_in.status = Some(ItemStatus::InProgress);
    untracked_ref_in.milestone_id = Some(m.id.clone());
    let untracked_ref = server.store.create_item(untracked_ref_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 500, std::slice::from_ref(&untracked_ref.id))
        .await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        2,
        "only Task A and Task B should be reclaimed and handed out"
    );
    let finished_after = server.store.get_item(&finished_refs.id).await?.unwrap();
    let moved_after = server.store.get_item(&moved_ref.id).await?.unwrap();
    let open_after = server.store.get_item(&open_ref.id).await?.unwrap();
    let untracked_after = server.store.get_item(&untracked_ref.id).await?.unwrap();
    assert_eq!(finished_after.assignee_id.as_deref(), Some("ada"));
    assert_eq!(moved_after.assignee_id.as_deref(), Some("ada"));
    assert!(open_after.assignee_id.is_none());
    assert_eq!(open_after.status, ItemStatus::InProgress);
    assert!(untracked_after.assignee_id.is_none());
    assert_eq!(untracked_after.status, ItemStatus::InProgress);

    // Also verify read-only project (`allow_agent_worktree_edit = false`) does not reclaim yet
    // still raises Needs You when only a Blocked check and an idle unassigned in_progress task exist.
    let ro_cfg = dispatch_config_for_alpha(false);
    let m_ro = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Read-only Project Milestone".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(2),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;
    let mut ro_blocked = new_item("alpha", "Human check in RO project", ItemKind::Task);
    ro_blocked.status = Some(ItemStatus::Blocked);
    ro_blocked.milestone_id = Some(m_ro.id.clone());
    server.store.create_item(ro_blocked).await?;
    let mut ro_orphan_in = new_item("alpha", "Idle orphan in RO project", ItemKind::Task);
    ro_orphan_in.status = Some(ItemStatus::InProgress);
    ro_orphan_in.milestone_id = Some(m_ro.id.clone());
    let ro_orphan = server.store.create_item(ro_orphan_in).await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&ro_cfg), Timestamp::now()).await?,
        0
    );
    assert_eq!(
        server.store.get_item(&ro_orphan.id).await?.unwrap().status,
        ItemStatus::InProgress
    );
    let ro_cards = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert!(
        ro_cards
            .iter()
            .any(|c| c.target == format!("milestone:{}", m_ro.id)),
        "expected Needs You card for m_ro despite idle unassigned in_progress task: {ro_cards:?}"
    );
    Ok(())
}

#[tokio::test]
async fn ac_open_on_merge_pr_task_ref_not_reclaimed_not_handed_out_and_surfaces_in_needs_you()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha(true);

    let ms_merged = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Merged PR Ref Human Checks".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    // Merged PR #320 referenced only via pr_task_refs by an unassigned in_progress task with
    // pr_number = None and unchecked acceptance criteria.
    let mut pr320 = new_item("alpha", "Merged PR #320", ItemKind::Pr);
    pr320.status = Some(ItemStatus::Merged);
    pr320.pr_number = Some(320);
    pr320.from_github_sync = true;
    server.store.create_item(pr320).await?;

    let mut wip_in = new_item("alpha", "Subtask awaiting manual check", ItemKind::Task);
    wip_in.status = Some(ItemStatus::InProgress);
    wip_in.milestone_id = Some(ms_merged.id.clone());
    wip_in.acceptance_criteria = vec![AcceptanceCriterion {
        id: "ac-qa-wip".to_string(),
        text: "Verify on device".to_string(),
        done: false,
        proof: None,
    }];
    let wip_item = server.store.create_item(wip_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 320, std::slice::from_ref(&wip_item.id))
        .await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: format!("item:{}", wip_item.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Open ACs Remaining] PR #320 merged.".to_string(),
            mentions: vec![],
            source: MessageSource::System,
            external_ref: Some(ac_open_on_merge_pr_external_ref(&wip_item.id, 320)),
        })
        .await?;

    // Ready task with pr_number = None, unchecked ACs, and a merged :pr: ref must not be handed out.
    let mut pr321 = new_item("alpha", "Merged PR #321", ItemKind::Pr);
    pr321.status = Some(ItemStatus::Merged);
    pr321.pr_number = Some(321);
    pr321.from_github_sync = true;
    server.store.create_item(pr321).await?;

    let mut ready_in = new_item("alpha", "Ready task awaiting manual check", ItemKind::Task);
    ready_in.status = Some(ItemStatus::Ready);
    ready_in.milestone_id = Some(ms_merged.id.clone());
    ready_in.acceptance_criteria = vec![AcceptanceCriterion {
        id: "ac-qa-ready".to_string(),
        text: "Confirm production behavior".to_string(),
        done: false,
        proof: None,
    }];
    let ready_item = server.store.create_item(ready_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 321, std::slice::from_ref(&ready_item.id))
        .await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: format!("item:{}", ready_item.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Open ACs Remaining] PR #321 merged.".to_string(),
            mentions: vec![],
            source: MessageSource::System,
            external_ref: Some(ac_open_on_merge_pr_external_ref(&ready_item.id, 321)),
        })
        .await?;

    // Negative control: milestone with a merged :pr: ref (#322) PLUS a newer open PR ref (#323)
    // must stay un-handed-out AND suppress Needs You until #323 merges.
    let ms_followup = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Follow-up PR Ref Active".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(2),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;
    let mut pr322 = new_item("alpha", "Merged PR #322", ItemKind::Pr);
    pr322.status = Some(ItemStatus::Merged);
    pr322.pr_number = Some(322);
    pr322.from_github_sync = true;
    server.store.create_item(pr322).await?;
    let mut pr323_in = new_item("alpha", "Open follow-up PR #323", ItemKind::Pr);
    pr323_in.status = Some(ItemStatus::InReview);
    pr323_in.pr_number = Some(323);
    pr323_in.from_github_sync = true;
    let pr323 = server.store.create_item(pr323_in).await?;

    let mut followup_in = new_item("alpha", "Task with merged and open PR refs", ItemKind::Task);
    followup_in.status = Some(ItemStatus::InProgress);
    followup_in.milestone_id = Some(ms_followup.id.clone());
    followup_in.acceptance_criteria = vec![AcceptanceCriterion {
        id: "ac-qa-followup".to_string(),
        text: "Final QA after follow-up".to_string(),
        done: false,
        proof: None,
    }];
    let followup_item = server.store.create_item(followup_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 322, std::slice::from_ref(&followup_item.id))
        .await?;
    server
        .store
        .record_pr_task_refs("alpha", 323, std::slice::from_ref(&followup_item.id))
        .await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: format!("item:{}", followup_item.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Open ACs Remaining] PR #322 merged.".to_string(),
            mentions: vec![],
            source: MessageSource::System,
            external_ref: Some(ac_open_on_merge_pr_external_ref(&followup_item.id, 322)),
        })
        .await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        0,
        "tasks kept open via ac-open-on-merge :pr: refs must never be handed out"
    );
    let wip_after = server.store.get_item(&wip_item.id).await?.unwrap();
    let ready_after = server.store.get_item(&ready_item.id).await?.unwrap();
    assert_eq!(wip_after.status, ItemStatus::InProgress);
    assert!(wip_after.assignee_id.is_none());
    assert_eq!(ready_after.status, ItemStatus::Ready);
    assert!(ready_after.assignee_id.is_none());

    let cards = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(
        cards.len(),
        1,
        "only ms_merged should raise Needs You while #323 is open: {cards:?}"
    );
    assert_eq!(cards[0].target, format!("milestone:{}", ms_merged.id));
    assert!(cards[0].details.contains(&wip_item.title));
    assert!(cards[0].details.contains(&ready_item.title));
    assert!(
        cards[0]
            .details
            .contains("(PR merged — unchecked acceptance criteria)")
    );

    // Once follow-up PR #323 merges, ms_followup raises Needs You too.
    server
        .store
        .update_item(
            &pr323.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..UpdateItem::default()
            },
        )
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        0
    );
    let cards_after = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert!(
        cards_after
            .iter()
            .any(|c| c.target == format!("milestone:{}", ms_followup.id)),
        "expected Needs You card for ms_followup after #323 merged: {cards_after:?}"
    );
    Ok(())
}

#[tokio::test]
async fn blocked_task_with_open_pr_ref_still_raises_needs_you() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha(true);

    let ms = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Blocked Task With Draft PR Ref".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    let mut blocked_in = new_item("alpha", "Blocked device check", ItemKind::Task);
    blocked_in.external_id = Some("dev-1".to_string());
    blocked_in.status = Some(ItemStatus::Blocked);
    blocked_in.milestone_id = Some(ms.id.clone());
    let blocked = server.store.create_item(blocked_in).await?;

    let mut draft_pr_in = new_item("alpha", "Open draft PR #330", ItemKind::Pr);
    draft_pr_in.status = Some(ItemStatus::InReview);
    draft_pr_in.is_draft = true;
    draft_pr_in.pr_number = Some(330);
    draft_pr_in.from_github_sync = true;
    server.store.create_item(draft_pr_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 330, std::slice::from_ref(&blocked.id))
        .await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), Timestamp::now()).await?,
        0
    );
    let cards = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    assert_eq!(cards.len(), 1, "expected Needs You card: {cards:?}");
    assert_eq!(cards[0].target, format!("milestone:{}", ms.id));
    assert!(cards[0].details.contains("dev-1"));
    Ok(())
}

#[tokio::test]
async fn returned_handout_releases_finished_pr_task_ref_and_keeps_open_ref() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha(true);

    let ms = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Returned Handout PR Refs".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;

    let mut closed_pr = new_item("alpha", "Closed PR #340", ItemKind::Pr);
    closed_pr.status = Some(ItemStatus::Closed);
    closed_pr.pr_number = Some(340);
    closed_pr.from_github_sync = true;
    server.store.create_item(closed_pr).await?;

    let mut retry_in = new_item("alpha", "Task with only closed PR ref", ItemKind::Task);
    retry_in.status = Some(ItemStatus::InProgress);
    retry_in.milestone_id = Some(ms.id.clone());
    let retry_item = server.store.create_item(retry_in).await?;
    server
        .store
        .record_pr_task_refs("alpha", 340, std::slice::from_ref(&retry_item.id))
        .await?;

    let now = Timestamp::now();
    let shift_id = milestone_auto_drive_shift_id(&ms.id);

    // Pass 1: reclaims `retry_item` and hands it out to `ada`.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let first_handout = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?
        .into_iter()
        .find(|h| h.item_id == retry_item.id && h.state == HandoutState::Open)
        .context("expected open handout")?;

    // Return the handout with `release = true` (same path as never-started/failed/rate-limited).
    server
        .store
        .close_work_queue_handout(bridge_core::CloseHandout {
            id: first_handout.id,
            state: HandoutState::Returned,
            note: Some("the turn never started".to_string()),
            release: true,
        })
        .await?;
    let after_return = server.store.get_item(&retry_item.id).await?.unwrap();
    assert_eq!(after_return.status, ItemStatus::Ready);
    assert!(after_return.assignee_id.is_none());

    // Pass 2: task is offered again cleanly instead of staying stranded on `ada`.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1,
        "released task with only finished refs must be handed out again"
    );
    let second_handout = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?
        .into_iter()
        .find(|h| h.item_id == retry_item.id && h.state == HandoutState::Open)
        .context("expected second open handout")?;

    // Negative control: once an open PR #341 references the task, returning with `release = true`
    // MUST keep the claim intact.
    let mut open_pr = new_item("alpha", "Open PR #341", ItemKind::Pr);
    open_pr.status = Some(ItemStatus::InReview);
    open_pr.pr_number = Some(341);
    open_pr.from_github_sync = true;
    server.store.create_item(open_pr).await?;
    server
        .store
        .record_pr_task_refs("alpha", 341, std::slice::from_ref(&retry_item.id))
        .await?;
    server
        .store
        .close_work_queue_handout(bridge_core::CloseHandout {
            id: second_handout.id,
            state: HandoutState::Returned,
            note: Some("the turn failed".to_string()),
            release: true,
        })
        .await?;
    let after_open_ref = server.store.get_item(&retry_item.id).await?.unwrap();
    assert_eq!(after_open_ref.status, ItemStatus::InProgress);
    assert_eq!(
        after_open_ref.assignee_id.as_deref(),
        Some(second_handout.agent_id.as_str())
    );
    Ok(())
}

fn dispatch_config_for_alpha_with_slots(allow_edit: bool, max_concurrent: usize) -> DispatchConfig {
    DispatchConfig::from_toml_str(&format!(
        r#"
enabled = true

[projects.alpha]
enabled = true
cwd = "/tmp/alpha"
allow_agent_worktree_edit = {allow_edit}

[[agents]]
agent_id = "ada"
runtime = "claude"
enabled = true
allowed_projects = ["alpha"]
permission_profile = "worktree_edit"
max_concurrent = {max_concurrent}
daily_turn_cap = 20

[[agents]]
agent_id = "bo"
runtime = "claude"
enabled = true
allowed_projects = ["alpha"]
permission_profile = "worktree_edit"
max_concurrent = {max_concurrent}
daily_turn_cap = 20
"#
    ))
    .expect("valid test dispatch config")
}

async fn seed_auto_drive_goal(
    server: &TestServer,
    project_slug: &str,
    title: &str,
    daily_turn_budget: u32,
    max_concurrent_tasks: u32,
    crew: Vec<GoalCrewMember>,
) -> Result<bridge_core::Goal> {
    let created = server
        .store
        .create_goal(CreateGoal {
            project_slug: project_slug.to_string(),
            title: title.to_string(),
            statement: "Drive linked work autonomously".to_string(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: Vec::new(),
            daily_turn_budget: Some(daily_turn_budget),
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "owner".to_string(),
        })
        .await?;
    let updated = server
        .store
        .set_goal_autonomy(
            &created.id,
            UpdateGoalAutonomy {
                autonomy_level: Some(GoalAutonomyLevel::PlanAndBuild),
                agent_edits: Some(true),
                auto_drive: Some(true),
                auto_merge: Some(false),
                auto_resume_daily: Some(false),
                max_concurrent_tasks: Some(max_concurrent_tasks),
                crew: Some(crew),
            },
        )
        .await?;
    Ok(updated)
}

#[tokio::test]
async fn goal_auto_drive_hands_out_direct_and_milestone_tasks_up_to_max_concurrent() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "bo", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha_with_slots(true, 2);

    // Goal with max_concurrent_tasks = 2 (agents together have 4 slots, so goal cap must govern).
    let goal =
        seed_auto_drive_goal(&server, "alpha", "Ship Goal Auto-Drive", 20, 2, Vec::new()).await?;
    let shift_id = goal_auto_drive_shift_id(&goal.id);

    // Linked milestone has auto_drive = false so only Goal Auto-Drive can hand out its tasks.
    let ms = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Goal Linked Milestone".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: false,
            created_by: "owner".to_string(),
        })
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Milestone,
            target_id: ms.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    // Unassigned in_progress direct task (P0) should be reclaimed and prioritized first.
    let mut direct_reclaim_in = new_item("alpha", "Direct P0 reclaim", ItemKind::Task);
    direct_reclaim_in.priority = Priority::P0;
    direct_reclaim_in.status = Some(ItemStatus::InProgress);
    let direct_reclaim = server.store.create_item(direct_reclaim_in).await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: direct_reclaim.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    // Direct ready task (P1).
    let mut direct_p1_in = new_item("alpha", "Direct P1 task", ItemKind::Task);
    direct_p1_in.priority = Priority::P1;
    let direct_p1 = server.store.create_item(direct_p1_in).await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: direct_p1.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    // Milestone-linked ready task (P2).
    let mut ms_p2_in = new_item("alpha", "Milestone P2 task", ItemKind::Task);
    ms_p2_in.priority = Priority::P2;
    ms_p2_in.milestone_id = Some(ms.id.clone());
    let ms_p2 = server.store.create_item(ms_p2_in).await?;

    // Milestone-linked P0 task blocked by an unresolved dependency -> must be skipped.
    let blocker = server
        .store
        .create_item(new_item("alpha", "Open blocker", ItemKind::Task))
        .await?;
    let mut ms_blocked_in = new_item("alpha", "Milestone blocked P0", ItemKind::Task);
    ms_blocked_in.priority = Priority::P0;
    ms_blocked_in.milestone_id = Some(ms.id.clone());
    ms_blocked_in.blocked_by = vec![blocker.id.clone()];
    let ms_blocked = server.store.create_item(ms_blocked_in).await?;

    // Unrelated P0 task outside the goal -> must never be handed out.
    let mut unrelated_in = new_item("alpha", "Unrelated P0 task", ItemKind::Task);
    unrelated_in.priority = Priority::P0;
    let unrelated = server.store.create_item(unrelated_in).await?;

    let now = Timestamp::now();
    // Pass 1: hands out P0 (reclaimed direct) + P1 (direct) and stops at max_concurrent_tasks = 2.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        2
    );

    let handouts = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?;
    assert_eq!(handouts.len(), 2);
    let handed_ids: Vec<&str> = handouts.iter().map(|h| h.item_id.as_str()).collect();
    assert!(handed_ids.contains(&direct_reclaim.id.as_str()));
    assert!(handed_ids.contains(&direct_p1.id.as_str()));
    assert!(!handed_ids.contains(&ms_p2.id.as_str()));
    assert!(!handed_ids.contains(&ms_blocked.id.as_str()));
    assert!(!handed_ids.contains(&unrelated.id.as_str()));

    let claimed_p0 = server.store.get_item(&direct_reclaim.id).await?.unwrap();
    assert_eq!(claimed_p0.status, ItemStatus::InProgress);
    assert_eq!(
        claimed_p0.lease_note.as_deref(),
        Some("Handed out by goal auto-drive")
    );
    let p0_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", direct_reclaim.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(p0_msgs.len(), 1);
    assert!(p0_msgs[0].body.contains("[Goal Auto-Drive]"));
    assert!(
        p0_msgs[0]
            .external_ref
            .as_deref()
            .is_some_and(|r| r.starts_with(WORK_QUEUE_EXTERNAL_REF_PREFIX))
    );

    // Pass 2 immediately while 2 tasks are in flight: must hand out 0.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );

    // Finish the first handout and close its item -> frees 1 slot -> milestone task ms_p2 gets handed out.
    let first_handout = handouts
        .iter()
        .find(|h| h.item_id == direct_reclaim.id)
        .context("first handout")?;
    server
        .store
        .update_item(
            &direct_reclaim.id,
            UpdateItem {
                status: Some(ItemStatus::Closed),
                ..UpdateItem::default()
            },
        )
        .await?;
    server
        .store
        .close_work_queue_handout(bridge_core::CloseHandout {
            id: first_handout.id.clone(),
            state: HandoutState::Finished,
            note: None,
            release: false,
        })
        .await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let ms_p2_after = server.store.get_item(&ms_p2.id).await?.unwrap();
    assert_eq!(ms_p2_after.status, ItemStatus::InProgress);
    assert_eq!(
        ms_p2_after.lease_note.as_deref(),
        Some("Handed out by goal auto-drive")
    );
    assert_eq!(
        server.store.get_item(&unrelated.id).await?.unwrap().status,
        ItemStatus::Ready
    );
    assert_eq!(
        server.store.get_item(&ms_blocked.id).await?.unwrap().status,
        ItemStatus::Ready
    );

    // Shared auto_drive milestone linked to the same goal must not double-hand out an item.
    let auto_ms = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Auto-Drive Milestone Also Linked".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(2),
            auto_drive: true,
            created_by: "owner".to_string(),
        })
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Milestone,
            target_id: auto_ms.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;
    server
        .store
        .set_goal_autonomy(
            &goal.id,
            UpdateGoalAutonomy {
                max_concurrent_tasks: Some(4),
                ..UpdateGoalAutonomy::default()
            },
        )
        .await?;
    let mut shared_in = new_item("alpha", "Shared milestone+goal task", ItemKind::Task);
    shared_in.milestone_id = Some(auto_ms.id.clone());
    let shared_task = server.store.create_item(shared_in).await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let all_handouts = server
        .store
        .list_work_queue_handouts(Some("alpha"), None)
        .await?;
    let shared_handouts: Vec<_> = all_handouts
        .iter()
        .filter(|h| h.item_id == shared_task.id && h.state == HandoutState::Open)
        .collect();
    assert_eq!(
        shared_handouts.len(),
        1,
        "shared milestone+goal item must only be handed out once: {shared_handouts:?}"
    );
    Ok(())
}

#[tokio::test]
async fn goal_auto_drive_filters_by_crew_and_respects_project_allowlist() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "bo", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha_with_slots(true, 2);

    // Pin goal crew strictly to `bo` (leaving `ada` idle even though `ada` is configured on alpha).
    let goal = seed_auto_drive_goal(
        &server,
        "alpha",
        "Crew Pinned Goal",
        20,
        4,
        vec![GoalCrewMember {
            agent_id: "bo".to_string(),
            role: GoalCrewRole::Builder,
        }],
    )
    .await?;
    let shift_id = goal_auto_drive_shift_id(&goal.id);

    let mut tasks = Vec::new();
    for idx in 1..=3 {
        let item = server
            .store
            .create_item(new_item(
                "alpha",
                &format!("Crew task {idx}"),
                ItemKind::Task,
            ))
            .await?;
        server
            .store
            .add_goal_link(AddGoalLink {
                goal_id: goal.id.clone(),
                target_kind: GoalLinkKind::Item,
                target_id: item.id.clone(),
                checklist_item_id: None,
                created_by: "owner".to_string(),
            })
            .await?;
        tasks.push(item);
    }

    let now = Timestamp::now();
    // `bo` has max_concurrent = 2, so only 2 tasks are handed out (all to `bo`); `ada` gets 0.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        2
    );
    let handouts = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?;
    assert_eq!(handouts.len(), 2);
    assert!(
        handouts.iter().all(|h| h.agent_id == "bo"),
        "only pinned crew member `bo` may receive handouts: {handouts:?}"
    );

    // Project allowlist ceiling always wins: restrict alpha to `ada` only -> even after freeing
    // `bo`'s handouts, neither `bo` (blocked by project allowlist) nor `ada` (not in crew) runs.
    for h in &handouts {
        server
            .store
            .close_work_queue_handout(bridge_core::CloseHandout {
                id: h.id.clone(),
                state: HandoutState::Finished,
                note: None,
                release: false,
            })
            .await?;
    }
    server
        .store
        .patch_project_dispatch_settings(
            "alpha",
            ProjectDispatchSettingsPatch {
                allowed_agents: Some(Some(vec!["ada".to_string()])),
                ..ProjectDispatchSettingsPatch::default()
            },
            "owner",
        )
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );
    assert_eq!(
        server.store.get_item(&tasks[2].id).await?.unwrap().status,
        ItemStatus::Ready
    );
    Ok(())
}

#[tokio::test]
async fn goal_auto_drive_stops_cleanly_at_daily_turn_budget_and_rejects_invalid_store_handouts()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "bo", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha_with_slots(true, 2);

    // Daily turn budget = 2 while max_concurrent_tasks = 4.
    let goal = seed_auto_drive_goal(&server, "alpha", "Budgeted Goal", 2, 4, Vec::new()).await?;
    let shift_id = goal_auto_drive_shift_id(&goal.id);

    let ms = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Budget Milestone".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: false,
            created_by: "owner".to_string(),
        })
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Milestone,
            target_id: ms.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    let mut ms_tasks = Vec::new();
    for idx in 1..=3 {
        let mut t = new_item("alpha", &format!("Budget task {idx}"), ItemKind::Task);
        t.milestone_id = Some(ms.id.clone());
        ms_tasks.push(server.store.create_item(t).await?);
    }
    let unlinked = server
        .store
        .create_item(new_item("alpha", "Unlinked task", ItemKind::Task))
        .await?;

    // Store guard: direct hand_out_task with allow_goal_auto_drive refuses an unlinked item.
    assert!(
        server
            .store
            .hand_out_task(HandOutTask {
                shift_id: shift_id.clone(),
                item_id: unlinked.id.clone(),
                agent_id: "ada".to_string(),
                lease_secs: 3600,
                allow_milestone_auto_drive: false,
                allow_goal_auto_drive: true,
            })
            .await?
            .is_none()
    );

    let now = Timestamp::now();
    // Pass 1: waiting-scope accounting stops at 2 handouts (matching daily_turn_budget = 2).
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        2
    );
    // Tasks created in the same millisecond are picked by random id, so read which two went out.
    let mut handed = Vec::new();
    let mut waiting = Vec::new();
    for task in &ms_tasks {
        match server.store.get_item(&task.id).await?.unwrap().status {
            ItemStatus::Ready => waiting.push(task),
            _ => handed.push(task),
        }
    }
    assert_eq!((handed.len(), waiting.len()), (2, 1));

    // Record a completed dispatch run on each handed-out task and settle its handout.
    for task in handed {
        seed_branch_route(
            &server,
            "alpha",
            "ada",
            &format!("item:{}", task.id),
            &format!("feat/{}", task.id),
            false,
        )
        .await?;
    }
    for h in server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?
    {
        server
            .store
            .close_work_queue_handout(bridge_core::CloseHandout {
                id: h.id,
                state: HandoutState::Finished,
                note: None,
                release: false,
            })
            .await?;
    }

    // Pass 2: daily_turn_budget (2) is spent -> 3rd task is NOT handed out.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );
    assert_eq!(
        server.store.get_item(&waiting[0].id).await?.unwrap().status,
        ItemStatus::Ready
    );
    Ok(())
}

#[tokio::test]
async fn stall_watchdog_nudges_expired_and_quiet_items_on_auto_drive_goal_within_budget()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;

    // No human WorkQueueShift and milestone auto_drive = false; only the Goal has auto_drive = true.
    let goal = seed_auto_drive_goal(&server, "alpha", "Watchdog Goal", 1, 2, Vec::new()).await?;
    let ms = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Goal Watchdog Milestone".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: false,
            created_by: "owner".to_string(),
        })
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Milestone,
            target_id: ms.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    // 1. Direct goal-linked item with expired lease.
    let expired_direct = server
        .store
        .create_item(new_item(
            "alpha",
            "Direct expired goal task",
            ItemKind::Task,
        ))
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: expired_direct.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: expired_direct.id.clone(),
            agent_id: "ada".to_string(),
            lease_secs: Some(0),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    // 2. Milestone-linked goal item that goes quiet with a live lease.
    let mut quiet_ms_in = new_item("alpha", "Milestone quiet goal task", ItemKind::Task);
    quiet_ms_in.milestone_id = Some(ms.id.clone());
    let quiet_ms = server.store.create_item(quiet_ms_in).await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: quiet_ms.id.clone(),
            agent_id: "ada".to_string(),
            lease_secs: Some(7_200),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    // 3. Control: unlinked expired item must NOT be nudged without a shift or auto_drive.
    let unlinked = server
        .store
        .create_item(new_item("alpha", "Unlinked expired task", ItemKind::Task))
        .await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: unlinked.id.clone(),
            agent_id: "ada".to_string(),
            lease_secs: Some(0),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    let base = Timestamp::now();
    // At +5m: expired_direct is nudged; unlinked stays quiet.
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), base.checked_add(5.minutes())?).await?,
        1
    );
    let direct_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", expired_direct.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(direct_msgs.len(), 1);
    assert!(direct_msgs[0].body.contains("[Stall: expired_lease]"));
    assert!(
        direct_msgs[0]
            .external_ref
            .as_deref()
            .is_some_and(|r| r.starts_with(AUTOPILOT_WORK_EXTERNAL_REF_PREFIX))
    );
    assert_eq!(direct_msgs[0].mentions, vec!["ada".to_string()]);
    let unlinked_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", unlinked.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(unlinked_msgs.len(), 0, "unlinked item must not be nudged");

    // At +50m: quiet_ms (milestone-linked QuietInProgress) is nudged too (plus attempt 2 on expired_direct).
    let posted_50m =
        run_stall_watchdog_pass(server.store.as_ref(), base.checked_add(50.minutes())?).await?;
    assert_eq!(posted_50m, 2);
    let quiet_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", quiet_ms.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(quiet_msgs.len(), 1);
    assert!(quiet_msgs[0].body.contains("[Stall: quiet_in_progress]"));

    // Spend the goal's daily_turn_budget (1) -> watchdog must suppress further nudges on both items.
    seed_branch_route(
        &server,
        "alpha",
        "ada",
        &format!("item:{}", expired_direct.id),
        "feat/budget-spent",
        false,
    )
    .await?;
    assert_eq!(
        run_stall_watchdog_pass(server.store.as_ref(), base.checked_add(120.minutes())?).await?,
        0,
        "stall watchdog must not nudge goal items once daily_turn_budget is spent"
    );
    Ok(())
}

fn dispatch_config_for_alpha_cross_model(max_concurrent: usize) -> DispatchConfig {
    DispatchConfig::from_toml_str(&format!(
        r#"
enabled = true

[projects.alpha]
enabled = true
cwd = "/tmp/alpha"
allow_agent_worktree_edit = true

[[agents]]
agent_id = "ada"
runtime = "claude"
enabled = true
allowed_projects = ["alpha"]
permission_profile = "worktree_edit"
max_concurrent = {max_concurrent}
daily_turn_cap = 20

[[agents]]
agent_id = "bo"
runtime = "claude"
enabled = true
allowed_projects = ["alpha"]
permission_profile = "worktree_edit"
max_concurrent = {max_concurrent}
daily_turn_cap = 20

[[agents]]
agent_id = "maya"
runtime = "agy"
enabled = true
allowed_projects = ["alpha"]
permission_profile = "worktree_edit"
max_concurrent = {max_concurrent}
daily_turn_cap = 20
"#
    ))
    .expect("valid cross-model test dispatch config")
}

async fn run_handout_turn(
    server: &TestServer,
    handout: &bridge_core::WorkQueueHandout,
    run_state: DispatchRunState,
    error: Option<&str>,
) -> Result<()> {
    let scope = format!("item:{}", handout.item_id);
    let claimed = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: handout.agent_id.clone(),
            project_slug: handout.project_slug.clone(),
            scope_key: scope.clone(),
            reply_channel: scope,
            runtime: "mock".to_string(),
            cwd: "/tmp/alpha".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            trigger_seq: handout.message_seq,
            trigger_source: MessageSource::System,
            trigger_author_id: SYSTEM_AUTHOR_ID.to_string(),
            trigger_author_role: Some(AgentRole::Agent),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-1".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await?;
    let run_id = claimed.run.context("claimed dispatch run")?.id;
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id,
            run_state,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(handout.message_seq),
            human_triggered: false,
            summary: None,
            error: error.map(ToString::to_string),
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn goal_auto_drive_and_stall_watchdog_skip_needs_human_tasks() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "bo", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha_with_slots(true, 2);

    let goal =
        seed_auto_drive_goal(&server, "alpha", "Human-Gated Goal", 20, 3, Vec::new()).await?;
    let shift_id = goal_auto_drive_shift_id(&goal.id);

    // 1. Ready task marked needs_human=true must be refused by store and skipped by Goal Auto-Drive.
    let mut human_ready_in = new_item("alpha", "Needs operator decision", ItemKind::Task);
    human_ready_in.priority = Priority::P0;
    human_ready_in.needs_human = true;
    let human_ready = server.store.create_item(human_ready_in).await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: human_ready.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    // Store guard refuses direct hand_out_task on a needs_human=true item.
    assert!(
        server
            .store
            .hand_out_task(HandOutTask {
                shift_id: shift_id.clone(),
                item_id: human_ready.id.clone(),
                agent_id: "ada".to_string(),
                lease_secs: 3600,
                allow_milestone_auto_drive: false,
                allow_goal_auto_drive: true,
            })
            .await?
            .is_none(),
        "store must refuse handing out needs_human=true items"
    );

    // 2. Normal linked task must still be handed out.
    let mut normal_in = new_item("alpha", "Regular agent task", ItemKind::Task);
    normal_in.priority = Priority::P2;
    let normal_task = server.store.create_item(normal_in).await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: normal_task.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    let now = Timestamp::now();
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let human_after = server.store.get_item(&human_ready.id).await?.unwrap();
    assert_eq!(human_after.status, ItemStatus::Ready);
    assert!(human_after.assignee_id.is_none());
    let normal_after = server.store.get_item(&normal_task.id).await?.unwrap();
    assert_eq!(normal_after.status, ItemStatus::InProgress);

    // Also verify project shifts skip needs_human=true items.
    let stop_at = format_timestamp(now.checked_add(2.hours())?);
    server
        .store
        .start_work_queue_shift("alpha", &stop_at, "owner")
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0,
        "project shift must skip needs_human=true items"
    );
    server.store.stop_work_queue_shift("alpha").await?;

    // 3. Stall watchdog must skip posting automatic agent nudges for needs_human=true items,
    //    while still nudging normal expired-lease goal items.
    let mut human_expired_in = new_item("alpha", "Expired human-gated task", ItemKind::Task);
    human_expired_in.needs_human = true;
    let human_expired = server.store.create_item(human_expired_in).await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: human_expired.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: human_expired.id.clone(),
            agent_id: "ada".to_string(),
            lease_secs: Some(0),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    let agent_expired = server
        .store
        .create_item(new_item(
            "alpha",
            "Expired agent-owned task",
            ItemKind::Task,
        ))
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: agent_expired.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;
    server
        .store
        .claim_item(ClaimItem {
            item_id: agent_expired.id.clone(),
            agent_id: "bo".to_string(),
            lease_secs: Some(0),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    let posted =
        run_stall_watchdog_pass(server.store.as_ref(), now.checked_add(5.minutes())?).await?;
    assert_eq!(
        posted, 1,
        "only the non-needs_human expired task should receive a stall nudge"
    );
    let human_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", human_expired.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert!(
        human_msgs.is_empty(),
        "stall watchdog must not nudge needs_human=true items: {human_msgs:?}"
    );
    let agent_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", agent_expired.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(agent_msgs.len(), 1);
    assert!(agent_msgs[0].body.contains("[Stall: expired_lease]"));
    Ok(())
}

#[tokio::test]
async fn goal_auto_drive_promotes_unblocked_backlog_respecting_blockers_needs_human_and_budget()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "bo", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha_with_slots(true, 2);

    // Goal with max_concurrent_tasks = 2 and generous budget.
    let goal = seed_auto_drive_goal(
        &server,
        "alpha",
        "Backlog Auto-Promote Goal",
        20,
        2,
        Vec::new(),
    )
    .await?;
    let shift_id = goal_auto_drive_shift_id(&goal.id);

    let ms = server
        .store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Backlog Milestone".to_string(),
            description: String::new(),
            status: Some(MilestoneStatus::Active),
            target_date: None,
            sort_order: Some(1),
            auto_drive: false,
            created_by: "owner".to_string(),
        })
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Milestone,
            target_id: ms.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    // Unresolved blocker + resolved blocker.
    let open_blocker = server
        .store
        .create_item(new_item("alpha", "Open blocker", ItemKind::Task))
        .await?;
    let mut closed_blocker_in = new_item("alpha", "Closed blocker", ItemKind::Task);
    closed_blocker_in.status = Some(ItemStatus::Closed);
    let closed_blocker = server.store.create_item(closed_blocker_in).await?;

    // 1. P0 needs_human backlog item -> must stay Backlog.
    let mut human_backlog_in = new_item("alpha", "Human backlog P0", ItemKind::Task);
    human_backlog_in.status = Some(ItemStatus::Backlog);
    human_backlog_in.priority = Priority::P0;
    human_backlog_in.needs_human = true;
    let human_backlog = server.store.create_item(human_backlog_in).await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: human_backlog.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    // 2. P0 blocked backlog item -> must stay Backlog until open_blocker resolves.
    let mut blocked_backlog_in = new_item("alpha", "Blocked backlog P0", ItemKind::Task);
    blocked_backlog_in.status = Some(ItemStatus::Backlog);
    blocked_backlog_in.priority = Priority::P0;
    blocked_backlog_in.blocked_by = vec![open_blocker.id.clone()];
    let blocked_backlog = server.store.create_item(blocked_backlog_in).await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: blocked_backlog.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    // 3. P1 direct backlog item whose blocker is Closed -> eligible!
    let mut unblocked_direct_in = new_item("alpha", "Unblocked direct P1", ItemKind::Task);
    unblocked_direct_in.status = Some(ItemStatus::Backlog);
    unblocked_direct_in.priority = Priority::P1;
    unblocked_direct_in.blocked_by = vec![closed_blocker.id.clone()];
    let unblocked_direct = server.store.create_item(unblocked_direct_in).await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: unblocked_direct.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    // 4. P2 milestone-linked unblocked backlog item -> eligible (fills slot 2 of 2)!
    let mut unblocked_ms_in = new_item("alpha", "Unblocked milestone P2", ItemKind::Bug);
    unblocked_ms_in.status = Some(ItemStatus::Backlog);
    unblocked_ms_in.priority = Priority::P2;
    unblocked_ms_in.milestone_id = Some(ms.id.clone());
    let unblocked_ms = server.store.create_item(unblocked_ms_in).await?;

    // 5. P3 direct unblocked backlog item -> stays Backlog because max_concurrent_tasks = 2.
    let mut overflow_in = new_item("alpha", "Overflow backlog P3", ItemKind::Task);
    overflow_in.status = Some(ItemStatus::Backlog);
    overflow_in.priority = Priority::P3;
    let overflow_backlog = server.store.create_item(overflow_in).await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: overflow_backlog.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    let now = Timestamp::now();
    // Pass 1: promotes and hands out P1 (direct) + P2 (milestone), stopping at max_concurrent_tasks = 2.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        2
    );
    assert_eq!(
        server
            .store
            .get_item(&unblocked_direct.id)
            .await?
            .unwrap()
            .status,
        ItemStatus::InProgress
    );
    assert_eq!(
        server
            .store
            .get_item(&unblocked_ms.id)
            .await?
            .unwrap()
            .status,
        ItemStatus::InProgress
    );
    assert_eq!(
        server
            .store
            .get_item(&human_backlog.id)
            .await?
            .unwrap()
            .status,
        ItemStatus::Backlog
    );
    assert_eq!(
        server
            .store
            .get_item(&blocked_backlog.id)
            .await?
            .unwrap()
            .status,
        ItemStatus::Backlog
    );
    assert_eq!(
        server
            .store
            .get_item(&overflow_backlog.id)
            .await?
            .unwrap()
            .status,
        ItemStatus::Backlog
    );

    // Resolve open_blocker and finish one in-flight task -> freed slot promotes P0 over P3.
    server
        .store
        .update_item(
            &open_blocker.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                ..UpdateItem::default()
            },
        )
        .await?;
    let first_handout = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?
        .into_iter()
        .find(|h| h.item_id == unblocked_direct.id)
        .context("expected handout for unblocked_direct")?;
    server
        .store
        .update_item(
            &unblocked_direct.id,
            UpdateItem {
                status: Some(ItemStatus::Closed),
                ..UpdateItem::default()
            },
        )
        .await?;
    server
        .store
        .close_work_queue_handout(bridge_core::CloseHandout {
            id: first_handout.id,
            state: HandoutState::Finished,
            note: None,
            release: false,
        })
        .await?;

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    assert_eq!(
        server
            .store
            .get_item(&blocked_backlog.id)
            .await?
            .unwrap()
            .status,
        ItemStatus::InProgress
    );
    assert_eq!(
        server
            .store
            .get_item(&overflow_backlog.id)
            .await?
            .unwrap()
            .status,
        ItemStatus::Backlog
    );

    // Budget guard: a goal whose daily_turn_budget is spent must NEVER promote backlog items.
    let tight_goal =
        seed_auto_drive_goal(&server, "alpha", "Tight Budget Goal", 1, 2, Vec::new()).await?;
    let mut b1_in = new_item("alpha", "Tight budget task 1", ItemKind::Task);
    b1_in.status = Some(ItemStatus::Backlog);
    b1_in.priority = Priority::P0;
    let b1 = server.store.create_item(b1_in).await?;
    let mut b2_in = new_item("alpha", "Tight budget task 2", ItemKind::Task);
    b2_in.status = Some(ItemStatus::Backlog);
    b2_in.priority = Priority::P1;
    let b2 = server.store.create_item(b2_in).await?;
    for id in [&b1.id, &b2.id] {
        server
            .store
            .add_goal_link(AddGoalLink {
                goal_id: tight_goal.id.clone(),
                target_kind: GoalLinkKind::Item,
                target_id: id.clone(),
                checklist_item_id: None,
                created_by: "owner".to_string(),
            })
            .await?;
    }

    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    assert_eq!(
        server.store.get_item(&b1.id).await?.unwrap().status,
        ItemStatus::InProgress
    );
    assert_eq!(
        server.store.get_item(&b2.id).await?.unwrap().status,
        ItemStatus::Backlog,
        "backlog item must not be promoted when remaining goal budget is already committed"
    );

    // Spend that 1 turn and settle b1 -> b2 must STILL remain in Backlog.
    let tight_shift = goal_auto_drive_shift_id(&tight_goal.id);
    let b1_handout = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&tight_shift))
        .await?
        .into_iter()
        .find(|h| h.item_id == b1.id)
        .context("expected b1 handout")?;
    run_handout_turn(&server, &b1_handout, DispatchRunState::Succeeded, None).await?;
    server
        .store
        .update_item(
            &b1.id,
            UpdateItem {
                status: Some(ItemStatus::Closed),
                ..UpdateItem::default()
            },
        )
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );
    assert_eq!(
        server.store.get_item(&b2.id).await?.unwrap().status,
        ItemStatus::Backlog,
        "backlog item must never be promoted once goal_budget_spent is true"
    );
    Ok(())
}

#[tokio::test]
async fn goal_auto_drive_injects_steering_focus_verbatim_into_handout_message() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    let cfg = dispatch_config_for_alpha_with_slots(true, 2);

    let goal =
        seed_auto_drive_goal(&server, "alpha", "Steering Focus Goal", 20, 2, Vec::new()).await?;
    let focus_text = "Prioritize zero-allocation parser benchmarks before adding new flags.";
    server
        .store
        .update_goal(
            &goal.id,
            UpdateGoal {
                steering_focus: Some(focus_text.to_string()),
                ..UpdateGoal::default()
            },
            "owner",
            true,
        )
        .await?;

    let focused_task = server
        .store
        .create_item(new_item("alpha", "Focused parser task", ItemKind::Task))
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: focused_task.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    let now = Timestamp::now();
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let focused_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", focused_task.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(focused_msgs.len(), 1);
    let expected_prefix = format!("**Current Goal Focus:** {focus_text}");
    assert!(
        focused_msgs[0].body.starts_with(&expected_prefix),
        "expected steering_focus block prepended verbatim, got:\n{}",
        focused_msgs[0].body
    );
    assert!(focused_msgs[0].body.contains("[Goal Auto-Drive]"));

    // Clear steering_focus and verify subsequent handouts omit the focus block.
    server
        .store
        .update_goal(
            &goal.id,
            UpdateGoal {
                clear_steering_focus: true,
                ..UpdateGoal::default()
            },
            "owner",
            true,
        )
        .await?;
    let plain_task = server
        .store
        .create_item(new_item(
            "alpha",
            "Unfocused follow-up task",
            ItemKind::Task,
        ))
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: plain_task.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let plain_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", plain_task.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(plain_msgs.len(), 1);
    assert!(!plain_msgs[0].body.contains("**Current Goal Focus:**"));
    Ok(())
}

#[tokio::test]
async fn goal_auto_drive_smart_cross_model_retry_and_deduplicated_unblock_huddle() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_project(&server, "alpha", Some("acme/alpha")).await?;
    // Two anthropic agents (`ada`, `bo`) and one google agent (`maya`).
    register_agent(&server, "ada", "claude-sonnet-4").await?;
    register_agent(&server, "bo", "claude-opus-4").await?;
    register_agent(&server, "maya", "gemini-2.5-pro").await?;
    let cfg = dispatch_config_for_alpha_cross_model(2);

    let goal =
        seed_auto_drive_goal(&server, "alpha", "Smart Retry Goal", 20, 2, Vec::new()).await?;
    let shift_id = goal_auto_drive_shift_id(&goal.id);

    // Seed prior completed handouts so `bo` has handed=1 and `maya` has handed=2 while `ada`
    // starts at handed=0. That ensures `ada` naturally receives attempts 1 and 2, AND proves that
    // on attempt 3 smart cross-model retry picks `maya` (different model family) ahead of both
    // `bo` (lower handed, same family as `ada`) and `ada` (2 failures).
    for (agent, title) in [
        ("bo", "Warmup task for bo"),
        ("maya", "Warmup task 1 for maya"),
        ("maya", "Warmup task 2 for maya"),
    ] {
        let warmup = server
            .store
            .create_item(new_item("alpha", title, ItemKind::Task))
            .await?;
        server
            .store
            .add_goal_link(AddGoalLink {
                goal_id: goal.id.clone(),
                target_kind: GoalLinkKind::Item,
                target_id: warmup.id.clone(),
                checklist_item_id: None,
                created_by: "owner".to_string(),
            })
            .await?;
        let h = server
            .store
            .hand_out_task(HandOutTask {
                shift_id: shift_id.clone(),
                item_id: warmup.id.clone(),
                agent_id: agent.to_string(),
                lease_secs: 3600,
                allow_milestone_auto_drive: false,
                allow_goal_auto_drive: true,
            })
            .await?
            .context("warmup handout")?;
        server
            .store
            .update_item(
                &warmup.id,
                UpdateItem {
                    status: Some(ItemStatus::Closed),
                    ..UpdateItem::default()
                },
            )
            .await?;
        server
            .store
            .close_work_queue_handout(bridge_core::CloseHandout {
                id: h.id,
                state: HandoutState::Finished,
                note: None,
                release: false,
            })
            .await?;
    }

    let tricky = server
        .store
        .create_item(new_item(
            "alpha",
            "Tricky parser lifetime bug",
            ItemKind::Bug,
        ))
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: tricky.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;

    let now = Timestamp::now();
    // Attempt 1: `ada` gets the task and fails.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let h1 = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?
        .into_iter()
        .find(|h| h.item_id == tricky.id && h.state == HandoutState::Open)
        .context("attempt 1 handout")?;
    assert_eq!(h1.agent_id, "ada");
    run_handout_turn(
        &server,
        &h1,
        DispatchRunState::Failed,
        Some("borrow checker error in parser"),
    )
    .await?;

    // Attempt 2: settles attempt 1 and retries with `ada` (only 1 failure so far, < 2).
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let h2 = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?
        .into_iter()
        .find(|h| h.item_id == tricky.id && h.state == HandoutState::Open)
        .context("attempt 2 handout")?;
    assert_eq!(h2.agent_id, "ada");
    run_handout_turn(
        &server,
        &h2,
        DispatchRunState::TimedOut,
        Some("timed out running integration tests"),
    )
    .await?;

    // Attempt 3: `ada` now has 2 failed/timed-out attempts -> smart cross-model retry must route
    // to `maya` (google family), skipping `ada` AND preferring `maya` over same-family `bo`!
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        1
    );
    let h3 = server
        .store
        .list_work_queue_handouts(Some("alpha"), Some(&shift_id))
        .await?
        .into_iter()
        .find(|h| h.item_id == tricky.id && h.state == HandoutState::Open)
        .context("attempt 3 handout")?;
    assert_eq!(
        h3.agent_id, "maya",
        "smart cross-model retry must route to alternate model-family agent `maya`"
    );

    // Verify failure-handoff context note referencing `ada`'s prior failure was posted.
    let msgs_after_handoff = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", tricky.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert!(
        msgs_after_handoff.iter().any(|m| {
            m.body.contains("[Goal Auto-Drive Handoff]")
                && m.body.contains("`ada`")
                && m.body.contains("`maya`")
                && m.body.contains("timed out running integration tests")
        }),
        "expected failure-handoff context note in item channel: {msgs_after_handoff:?}"
    );

    // Now `maya` (second distinct model family) fails on the same item.
    run_handout_turn(
        &server,
        &h3,
        DispatchRunState::Failed,
        Some("reproduced deadlock under concurrent load"),
    )
    .await?;

    // Next pass: 2 distinct model families (`anthropic` + `google`) failed -> stop handing out
    // and post ONE deduplicated `goal-unblock:<goal_id>:<item_id>` Unblock Huddle!
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0,
        "must stop blind retries once 2 distinct model families fail"
    );
    let expected_huddle_ref = format!(
        "{GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX}{}:{}",
        goal.id, tricky.id
    );
    let msgs_after_huddle = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", tricky.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    let huddles: Vec<_> = msgs_after_huddle
        .iter()
        .filter(|m| m.external_ref.as_deref() == Some(expected_huddle_ref.as_str()))
        .collect();
    assert_eq!(
        huddles.len(),
        1,
        "expected exactly one unblock huddle message: {msgs_after_huddle:?}"
    );
    assert!(huddles[0].body.contains("[Goal Unblock Huddle]"));
    assert!(huddles[0].mentions.contains(&"ada".to_string()));
    assert!(huddles[0].mentions.contains(&"maya".to_string()));
    assert!(huddles[0].body.contains("@ada"));
    assert!(huddles[0].body.contains("@maya"));

    // Repeating run_queue_pass must never duplicate the huddle or re-hand out the task.
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );
    let msgs_after_repeat = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", tricky.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    let repeat_huddles = msgs_after_repeat
        .iter()
        .filter(|m| m.external_ref.as_deref() == Some(expected_huddle_ref.as_str()))
        .count();
    assert_eq!(
        repeat_huddles, 1,
        "unblock huddle must remain strictly deduplicated per (goal, item)"
    );

    // Budget guard: when goal_budget_spent is true, no unblock huddle may be posted.
    let budget_goal = seed_auto_drive_goal(
        &server,
        "alpha",
        "Zero Budget Huddle Goal",
        2,
        2,
        Vec::new(),
    )
    .await?;
    let budget_task = server
        .store
        .create_item(new_item("alpha", "Exhausted budget task", ItemKind::Task))
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: budget_goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: budget_task.id.clone(),
            checklist_item_id: None,
            created_by: "owner".to_string(),
        })
        .await?;
    let budget_shift = goal_auto_drive_shift_id(&budget_goal.id);
    for agent in ["ada", "maya"] {
        let h = server
            .store
            .hand_out_task(HandOutTask {
                shift_id: budget_shift.clone(),
                item_id: budget_task.id.clone(),
                agent_id: agent.to_string(),
                lease_secs: 3600,
                allow_milestone_auto_drive: false,
                allow_goal_auto_drive: true,
            })
            .await?
            .context("budget goal handout")?;
        run_handout_turn(&server, &h, DispatchRunState::Failed, Some("boom")).await?;
        server
            .store
            .close_work_queue_handout(bridge_core::CloseHandout {
                id: h.id,
                state: HandoutState::Finished,
                note: Some("the turn failed".to_string()),
                release: true,
            })
            .await?;
    }
    assert_eq!(
        run_queue_pass(server.store.as_ref(), Some(&cfg), now).await?,
        0
    );
    let budget_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("alpha".to_string()),
            channel: Some(format!("item:{}", budget_task.id)),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert!(
        !budget_msgs.iter().any(|m| {
            m.external_ref
                .as_deref()
                .is_some_and(|r| r.starts_with(GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX))
        }),
        "must not post unblock huddle when goal_budget_spent is true: {budget_msgs:?}"
    );
    Ok(())
}
