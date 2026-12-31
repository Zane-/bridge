//! End-to-end tests for the stall watchdog, `GET /api/stalled`, milestone `auto_drive`
//! (REST CRUD + `work_queue::run_queue_pass`), and branch-owning PR wakeup routing.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use std::time::Duration;

use anyhow::{Context, Result};
use bridge_core::{
    AUTOPILOT_EXTERNAL_REF_PREFIX, AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, AgentRole, AutopilotAction,
    AutopilotTrigger, ClaimDispatch, ClaimItem, CompleteDispatchRun, CreateAutopilotRule,
    CreateInvite, CreateItem, CreateMilestone, DispatchRunState, HandoutState, ItemKind,
    ItemStatus, MemberRole, MessageSource, MilestoneStatus, Origin, PermissionProfile, PostMessage,
    Priority, ProjectDispatchSettingsPatch, ReadMessagesFilter, RedeemInvite, RegisterAgent,
    ReviewVerdict, SessionState, StallKind, StalledItem, SubmitReview, UpdateItem, UpsertProject,
    WORK_QUEUE_EXTERNAL_REF_PREFIX, WorkItem, milestone_auto_drive_shift_id,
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
