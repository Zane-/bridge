//! Background & manual structured Goal check-in engine (`1067ecab`).
//!
//! Each round:
//! 1. Checks global pause (for automatic triggers) and per-goal UTC daily turn budget (across the
//!    goal's thread and linked items/threads in `dispatch_runs`).
//! 2. For numeric goals with a `verify_suite`, resolves the project's default-branch tip commit
//!    SHA (never trusting unmerged PR branch runs), reuses a passing run with matching argv or
//!    queues `start_verifications`, and parses the metric value from `log_tail` into `hub_measured`.
//! 3. Opens a structured round post authored by `bridge` (`MessageSource::System`, read-only per
//!    `resolve_turn_permission_profile_for_project`) in the goal's thread with sections:
//!    Evidence delta -> Blockers -> Ideas & hypotheses -> Linked tasks.
//! 4. Stops the goal when out of daily turns (`paused`), target met (`paused`, never auto-`met` —
//!    human sign-off Decision card required), or flat for `N` check-ins (`stalled`), and raises a
//!    Decision card for stop states and fresh metric regressions.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Duration;

#[cfg(test)]
use bridge_core::resolve_goal_decision_transition;
use bridge_core::{
    AgentDispatchSettings, AgentPresence, AgentRole, ApprovalKind, ApprovalOptionInput,
    ApprovalOptionSpec, ApprovalRequest, ApprovalState, BridgeError, BridgeResult, CreateApproval,
    CreateGoalCheckin, CreateThread, FinalizeGoalCheckin, ForumThread, GOAL_CHECKIN_DAILY_SECS,
    GOAL_CHECKIN_EVERY6H_SECS, GOAL_CHECKIN_EXTERNAL_REF_PREFIX, Goal, GoalAutonomyLevel,
    GoalCheckin, GoalCheckinCadence, GoalCheckinStatus, GoalCheckinTrigger, GoalEvidence,
    GoalEvidenceSource, GoalKind, GoalLinkKind, GoalStatus, GoalStopReason, HubEvent, ItemFilter,
    ItemKind, ItemStatus, MAX_GOAL_STEERING_FOCUS_CHARS, MessageSource, Milestone, MilestoneStatus,
    PostMessage, ProjectDispatchSettings, SYSTEM_AUTHOR_ID, VerificationFilter, VerificationRun,
    VerificationState, VerifySuite, WorkItem, is_expired, model_family, now_utc,
    parse_metric_from_log, parse_timestamp, start_of_utc_day, thread_channel, utc_date_key,
};
use bridge_mcp::{VerifyRequest, start_verifications};
use tokio::sync::{broadcast, watch};
use tracing::warn;

use crate::autopilots::sanitize_untrusted_snippet;
use crate::state::AppState;
use crate::verify::resolve_default_branch_sha;

const CHECKIN_TICK_INTERVAL: Duration = Duration::from_secs(60);
const ORPHAN_PENDING_NO_RUN_SECS: i64 = 60;
const UNPOSTED_RETRY_MIN_AGE_SECS: u64 = 60;
const FALLBACK_CHANNEL: &str = "general";
const MAX_HYPOTHESES_IN_ROUND: usize = 8;
const MAX_LINKED_ITEMS_IN_ROUND: usize = 12;
const MAX_BLOCKERS_IN_ROUND: usize = 8;
const DECISION_TTL_SECS: u64 = 72 * 60 * 60;

/// Runs the background Goal check-in worker until `shutdown_rx` signals `true`.
pub async fn run_goal_checkin_worker(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    let mut rx = state.store.subscribe();
    let mut tick = tokio::time::interval(CHECKIN_TICK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip immediate tick so startup stays quiet until the first interval elapses.
    tick.tick().await;

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            event = rx.recv() => {
                match event {
                    Ok(ev) => handle_hub_event(&state, ev).await,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "goal check-in worker lagged on hub event stream");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = tick.tick() => {
                sweep_pending_checkins(&state).await;
                run_due_goal_checkins(&state).await;
            }
        }
    }
}

/// Evaluates live hub events relevant to goal check-ins.
pub(crate) async fn handle_hub_event(state: &AppState, event: HubEvent) {
    match event {
        HubEvent::VerificationUpdated(run) => {
            if run.state.is_terminal() {
                finalize_for_verification_run(state, &run).await;
            }
        }
        HubEvent::ItemUpdated(item)
            if item.status == ItemStatus::Merged
                && (item.kind == ItemKind::Pr || item.pr_number.is_some()) =>
        {
            on_pr_merged(state, &item).await;
        }
        HubEvent::ApprovalUpdated(approval)
            if approval.kind == ApprovalKind::Decision
                && approval.state == ApprovalState::Decided =>
        {
            apply_goal_decision(state, &approval).await;
        }
        _ => {}
    }
}

async fn find_pending_checkin(
    state: &AppState,
    goal_id: &str,
) -> BridgeResult<Option<GoalCheckin>> {
    Ok(state
        .store
        .list_goal_checkins(goal_id, 10)
        .await?
        .into_iter()
        .find(|c| c.status == GoalCheckinStatus::AwaitingMeasurement))
}

/// Operator-triggered manual check-in (`POST /api/goals/{id}/checkin`).
///
/// If a check-in round for this goal is already `awaiting_measurement`, returns that pending
/// round instead of opening a duplicate round on the same verification run.
///
/// # Errors
/// Returns [`BridgeError::NotFound`] if the goal does not exist, or [`BridgeError::Conflict`] if
/// the goal is not `active`.
pub(crate) async fn trigger_goal_checkin_now(
    state: &AppState,
    goal_id: &str,
    actor_id: &str,
) -> BridgeResult<(GoalCheckin, Goal)> {
    let goal = state
        .store
        .get_goal(goal_id.trim())
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{}'", goal_id.trim())))?;
    if goal.status != GoalStatus::Active {
        return Err(BridgeError::Conflict(format!(
            "goal '{}' is '{}'; only active goals can run a check-in",
            goal.id, goal.status
        )));
    }
    if let Some(pending) = find_pending_checkin(state, &goal.id).await? {
        return Ok((pending, goal));
    }
    let trigger_ref = format!("manual:{}:{}", actor_id.trim(), now_utc().as_nanosecond());
    if let Some(result) =
        start_goal_checkin(state, &goal, GoalCheckinTrigger::Manual, &trigger_ref, true).await?
    {
        return Ok(result);
    }
    // Concurrent click beat us to opening a pending round: return that round cleanly.
    if let Some(pending) = find_pending_checkin(state, &goal.id).await? {
        let latest_goal = state.store.get_goal(&goal.id).await?.unwrap_or(goal);
        return Ok((pending, latest_goal));
    }
    Err(BridgeError::Conflict(
        "check-in round was skipped or deduplicated".into(),
    ))
}

/// Kicks off an immediate Round 1 check-in when an admin activates a `draft` goal for the first
/// time, and launches a write-enabled kickoff planning wave when the goal has agent edits enabled
/// and zero open linked tasks or milestones.
pub(crate) async fn trigger_goal_checkin_on_activate(state: &AppState, goal: &Goal) {
    if goal.status != GoalStatus::Active || is_dispatch_paused(state).await {
        return;
    }
    let has_any_checkin = state
        .store
        .list_goal_checkins(&goal.id, 1)
        .await
        .map_or(true, |rows| !rows.is_empty());
    if !has_any_checkin {
        let trigger_ref = format!("activate:{}", goal.id);
        if let Err(err) =
            start_goal_checkin(state, goal, GoalCheckinTrigger::Manual, &trigger_ref, false).await
        {
            warn!(goal = %goal.id, error = %err, "activation goal check-in failed");
        }
    }

    let latest = state
        .store
        .get_goal(&goal.id)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| goal.clone());
    if latest.status != GoalStatus::Active
        || !latest.autonomy.agent_edits
        || latest.autonomy.autonomy_level == GoalAutonomyLevel::Advise
    {
        return;
    }
    let (linked_items, linked_milestones) = load_linked_entities(state, &latest).await;
    let has_open_items = linked_items.iter().any(|item| {
        item.archived_at.is_none()
            && !matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
    });
    let has_open_milestones = linked_milestones
        .iter()
        .any(|ms| ms.status != MilestoneStatus::Completed);
    if !has_open_items
        && !has_open_milestones
        && let Err(err) = crate::goal_meetings::trigger_goal_plan_on_activate(state, &latest).await
    {
        warn!(goal = %latest.id, error = %err, "activation kickoff goal planning failed");
    }
}

/// Triggers an immediate check-in after an approved checklist step sign-off completes every
/// checklist item, so the hub pauses the goal and opens the `goal_met_signoff` Decision card.
pub(crate) async fn trigger_goal_checkin_for_step_met(
    state: &AppState,
    goal: &Goal,
    submission_id: &str,
) {
    if goal.status != GoalStatus::Active {
        return;
    }
    let trigger_ref = format!("step-met:{}", submission_id.trim());
    if let Err(err) =
        start_goal_checkin(state, goal, GoalCheckinTrigger::Manual, &trigger_ref, false).await
    {
        warn!(goal = %goal.id, submission = %submission_id, error = %err, "step-met goal check-in failed");
    }
}

async fn run_due_goal_checkins(state: &AppState) {
    if is_dispatch_paused(state).await {
        return;
    }
    let Ok(goals) = state.store.list_active_goals_for_checkin().await else {
        return;
    };
    let now = now_utc();
    for goal in goals {
        let (interval_secs, trigger_ref) = match goal.checkin_cadence {
            GoalCheckinCadence::Every6h => (
                GOAL_CHECKIN_EVERY6H_SECS,
                format!(
                    "sched:every_6h:{}",
                    now.as_second() / GOAL_CHECKIN_EVERY6H_SECS
                ),
            ),
            GoalCheckinCadence::Daily => (
                GOAL_CHECKIN_DAILY_SECS,
                format!("sched:daily:{}", utc_date_key(now)),
            ),
            GoalCheckinCadence::Manual | GoalCheckinCadence::OnMerge => continue,
        };
        let last_checkin = match state.store.list_goal_checkins(&goal.id, 1).await {
            Ok(rows) => rows.into_iter().next(),
            Err(_) => continue,
        };
        if let Some(last) = last_checkin {
            let Ok(last_ts) = parse_timestamp(&last.created_at) else {
                continue;
            };
            if (now - last_ts).as_secs() < interval_secs {
                continue;
            }
        }
        if let Err(err) = start_goal_checkin(
            state,
            &goal,
            GoalCheckinTrigger::Schedule,
            &trigger_ref,
            false,
        )
        .await
        {
            warn!(goal = %goal.id, error = %err, "scheduled goal check-in failed");
        }
    }
}

fn merge_trigger_ref(item: &WorkItem) -> String {
    let sha_suffix = item
        .head_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("merged");
    format!("merge:{}:{sha_suffix}", item.id)
}

pub(crate) fn item_matches_goal(goal: &Goal, item: &WorkItem) -> bool {
    goal.links.iter().any(|link| match link.target_kind {
        GoalLinkKind::Item => {
            link.target_id == item.id || item.parent_id.as_deref() == Some(link.target_id.as_str())
        }
        GoalLinkKind::Milestone => item.milestone_id.as_deref() == Some(link.target_id.as_str()),
        GoalLinkKind::Thread => false,
    })
}

pub(crate) fn item_matches_goal_with_parent(
    goal: &Goal,
    item: &WorkItem,
    parent: Option<&WorkItem>,
) -> bool {
    item_matches_goal(goal, item) || parent.is_some_and(|p| item_matches_goal(goal, p))
}

async fn on_pr_merged(state: &AppState, item: &WorkItem) {
    if is_dispatch_paused(state).await {
        return;
    }
    let Ok(goals) = state.store.list_active_goals_for_checkin().await else {
        return;
    };
    let parent_item = if let Some(ref pid) = item.parent_id {
        state.store.get_item(pid).await.ok().flatten()
    } else {
        None
    };
    let trigger_ref = merge_trigger_ref(item);
    for goal in goals {
        if goal.checkin_cadence != GoalCheckinCadence::OnMerge
            || !goal.project_slug.eq_ignore_ascii_case(&item.project_slug)
        {
            continue;
        }
        if !item_matches_goal_with_parent(&goal, item, parent_item.as_ref()) {
            continue;
        }
        if let Err(err) = start_goal_checkin(
            state,
            &goal,
            GoalCheckinTrigger::OnMerge,
            &trigger_ref,
            false,
        )
        .await
        {
            warn!(goal = %goal.id, pr = %item.id, error = %err, "on_merge goal check-in failed");
        }
    }
}

async fn sweep_pending_checkins(state: &AppState) {
    if let Ok(pending) = state.store.list_all_pending_goal_checkins().await {
        let now = now_utc();
        for checkin in pending {
            let Some(ref run_id) = checkin.verification_run_id else {
                let is_orphaned = parse_timestamp(&checkin.created_at).map_or(true, |ts| {
                    (now - ts).as_secs() >= ORPHAN_PENDING_NO_RUN_SECS
                });
                if is_orphaned {
                    let _ = state
                        .store
                        .finalize_goal_checkin(FinalizeGoalCheckin {
                            checkin_id: checkin.id,
                            parsed_metric: None,
                            verification_run_id: None,
                            evidence_summary: String::new(),
                            expected_sha: checkin.target_sha,
                            recorded_by: SYSTEM_AUTHOR_ID.to_string(),
                            turns_used_today: checkin.turns_used_today,
                            summary:
                                "Cancelled: orphaned pending check-in without a verification run."
                                    .to_string(),
                            cancel: true,
                            allow_flat_increment: false,
                        })
                        .await;
                }
                continue;
            };
            match state.store.get_verification_run(run_id).await {
                Ok(Some(run)) if run.state.is_terminal() => {
                    finalize_for_verification_run(state, &run).await;
                }
                Ok(None) => {
                    let _ = state
                        .store
                        .finalize_goal_checkin(FinalizeGoalCheckin {
                            checkin_id: checkin.id,
                            parsed_metric: None,
                            verification_run_id: Some(run_id.clone()),
                            evidence_summary: String::new(),
                            expected_sha: checkin.target_sha,
                            recorded_by: SYSTEM_AUTHOR_ID.to_string(),
                            turns_used_today: checkin.turns_used_today,
                            summary: format!("Verification run '{run_id}' no longer exists."),
                            cancel: false,
                            allow_flat_increment: false,
                        })
                        .await;
                }
                _ => {}
            }
        }
    }
    retry_unposted_finalized_checkins(state).await;
    reconcile_pending_goal_decisions(state).await;
}

async fn retry_unposted_finalized_checkins(state: &AppState) {
    let Ok(unposted) = state
        .store
        .list_unposted_finalized_goal_checkins(UNPOSTED_RETRY_MIN_AGE_SECS)
        .await
    else {
        return;
    };
    for checkin in unposted {
        let Ok(Some(goal)) = state.store.get_goal(&checkin.goal_id).await else {
            continue;
        };
        let fresh_ev = if let Some(ref ev_id) = checkin.evidence_id {
            state
                .store
                .list_goal_evidence(&goal.id, Some(GoalEvidenceSource::HubMeasured), 50)
                .await
                .ok()
                .and_then(|rows| rows.into_iter().find(|ev| ev.id == *ev_id))
        } else {
            None
        };
        let _ = post_checkin_round_and_decisions(state, &checkin, &goal, fresh_ev.as_ref()).await;
    }
}

async fn reconcile_pending_goal_decisions(state: &AppState) {
    let Ok(approval_ids) = state.store.list_unapplied_goal_checkin_decisions().await else {
        return;
    };
    for approval_id in approval_ids {
        reconcile_goal_decision(state, &approval_id).await;
    }
}

async fn reconcile_goal_decision(state: &AppState, approval_id: &str) {
    if let Err(err) = state.store.apply_goal_checkin_decision(approval_id).await {
        warn!(
            approval = %approval_id,
            error = %err,
            "failed to apply goal decision card choice"
        );
    }
}

struct CheckinCtx<'a> {
    goal: &'a Goal,
    trigger_kind: GoalCheckinTrigger,
    trigger_ref: &'a str,
    turns_used_today: u32,
}

async fn finish_without_run(
    state: &AppState,
    ctx: &CheckinCtx<'_>,
    summary: String,
    allow_flat_increment: bool,
) -> BridgeResult<Option<(GoalCheckin, Goal)>> {
    create_and_finalize_immediate(
        state,
        ctx.goal,
        ctx.trigger_kind,
        ctx.trigger_ref,
        ctx.turns_used_today,
        None,
        None,
        None,
        None,
        Vec::new(),
        String::new(),
        summary,
        allow_flat_increment,
    )
    .await
}

async fn resolve_goal_default_branch_sha(
    state: &AppState,
    project_slug: &str,
) -> Result<String, String> {
    let mcp = state.mcp_state();
    let repo_dir = mcp
        .hooks
        .project_repo_dir(project_slug)
        .await
        .map_err(|err| err.to_string())?;
    let default_branch = state
        .store
        .get_project(project_slug)
        .await
        .map_err(|err| err.to_string())?
        .map(|p| p.default_branch.trim().to_string())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "main".to_string());
    resolve_default_branch_sha(&repo_dir, &default_branch)
        .await
        .map_err(|err| format!("could not resolve '{default_branch}' SHA ({err})"))
}

async fn start_numeric_suite_checkin(
    state: &AppState,
    ctx: &CheckinCtx<'_>,
    suite_name: &str,
) -> BridgeResult<Option<(GoalCheckin, Goal)>> {
    let Some(suite) = configured_verify_suite(state, &ctx.goal.project_slug, suite_name).await
    else {
        return finish_without_run(
            state,
            ctx,
            format!(
                "Measurement unavailable: verify_suite '{suite_name}' is not configured in project settings."
            ),
            false,
        )
        .await;
    };

    let target_sha = match resolve_goal_default_branch_sha(state, &ctx.goal.project_slug).await {
        Ok(sha) => sha,
        Err(err) => {
            return finish_without_run(
                state,
                ctx,
                format!("Measurement unavailable: {err}."),
                false,
            )
            .await;
        }
    };

    let existing_runs = state
        .store
        .list_verification_runs(VerificationFilter {
            project_slug: Some(ctx.goal.project_slug.clone()),
            sha: Some(target_sha.clone()),
            suite: Some(suite.name.clone()),
            limit: Some(25),
        })
        .await
        .unwrap_or_default();
    let latest_matching = existing_runs.iter().find(|r| {
        r.sha.eq_ignore_ascii_case(&target_sha)
            && r.suite.eq_ignore_ascii_case(&suite.name)
            && r.command == suite.command
    });

    if let Some(run) = latest_matching {
        match run.state {
            VerificationState::Passed => {
                return finish_from_passed_run(state, ctx, target_sha, run, suite).await;
            }
            VerificationState::Queued | VerificationState::Running => {
                return open_awaiting_checkin(
                    state,
                    ctx.goal,
                    ctx.trigger_kind,
                    ctx.trigger_ref,
                    ctx.turns_used_today,
                    target_sha,
                    run.id.clone(),
                    suite,
                )
                .await;
            }
            VerificationState::Failed
            | VerificationState::TimedOut
            | VerificationState::Error
            | VerificationState::Skipped => {}
        }
    }

    let force = latest_matching.is_some_and(|r| r.state == VerificationState::Skipped);
    launch_suite_and_await(state, ctx, target_sha, suite, force).await
}

async fn finish_from_passed_run(
    state: &AppState,
    ctx: &CheckinCtx<'_>,
    target_sha: String,
    run: &VerificationRun,
    suite: VerifySuite,
) -> BridgeResult<Option<(GoalCheckin, Goal)>> {
    let parsed = parse_metric_from_log(
        &run.log_tail,
        ctx.goal.metric_name.as_deref(),
        ctx.goal.metric_unit.as_deref(),
    );
    let (summary, ev_summary, allow_flat) = describe_parsed_run_metric(ctx.goal, run, parsed);
    create_and_finalize_immediate(
        state,
        ctx.goal,
        ctx.trigger_kind,
        ctx.trigger_ref,
        ctx.turns_used_today,
        Some(target_sha),
        Some(run.id.clone()),
        parsed,
        Some(run.id.clone()),
        suite.command,
        ev_summary,
        summary,
        allow_flat,
    )
    .await
}

async fn launch_suite_and_await(
    state: &AppState,
    ctx: &CheckinCtx<'_>,
    target_sha: String,
    suite: VerifySuite,
    force: bool,
) -> BridgeResult<Option<(GoalCheckin, Goal)>> {
    let mcp = state.mcp_state();
    let started_val = match start_verifications(
        &mcp,
        SYSTEM_AUTHOR_ID,
        VerifyRequest {
            project_slug: ctx.goal.project_slug.clone(),
            sha: target_sha.clone(),
            suites: Some(vec![suite.name.clone()]),
            force,
        },
    )
    .await
    {
        Ok(val) => val,
        Err(err) => {
            return create_and_finalize_immediate(
                state,
                ctx.goal,
                ctx.trigger_kind,
                ctx.trigger_ref,
                ctx.turns_used_today,
                Some(target_sha),
                None,
                None,
                None,
                suite.command,
                String::new(),
                format!("Failed to start verification suite '{}': {err}", suite.name),
                false,
            )
            .await;
        }
    };

    let Some(run_id) = extract_started_or_reused_run_id(&started_val) else {
        return create_and_finalize_immediate(
            state,
            ctx.goal,
            ctx.trigger_kind,
            ctx.trigger_ref,
            ctx.turns_used_today,
            Some(target_sha),
            None,
            None,
            None,
            suite.command,
            String::new(),
            format!(
                "Hub verification did not return a run ID for suite '{}'.",
                suite.name
            ),
            false,
        )
        .await;
    };

    open_awaiting_checkin(
        state,
        ctx.goal,
        ctx.trigger_kind,
        ctx.trigger_ref,
        ctx.turns_used_today,
        target_sha,
        run_id,
        suite,
    )
    .await
}

fn describe_parsed_run_metric(
    goal: &Goal,
    run: &VerificationRun,
    parsed: Option<f64>,
) -> (String, String, bool) {
    let short = &run.sha[..8.min(run.sha.len())];
    match parsed {
        Some(val) => (
            format!(
                "Measured {val}{} from suite '{}' @ {short} (run {}).",
                unit_suffix(goal.metric_unit.as_deref()),
                run.suite,
                short_id(&run.id)
            ),
            format!(
                "Hub check-in parsed {val}{} from '{}' @ {short}",
                unit_suffix(goal.metric_unit.as_deref()),
                run.suite
            ),
            true,
        ),
        None => (
            format!(
                "Suite '{}' passed @ {short} (run {}), but emitted no parseable metric (expected BRIDGE_METRIC: <value> or <metric_name>: <value>).",
                run.suite,
                short_id(&run.id)
            ),
            String::new(),
            false,
        ),
    }
}

async fn start_goal_checkin(
    state: &AppState,
    goal: &Goal,
    trigger_kind: GoalCheckinTrigger,
    trigger_ref: &str,
    _manual: bool,
) -> BridgeResult<Option<(GoalCheckin, Goal)>> {
    if find_pending_checkin(state, &goal.id).await?.is_some() {
        return Ok(None);
    }

    let turns_used_today = compute_turns_used_today(state, goal).await;
    let ctx = CheckinCtx {
        goal,
        trigger_kind,
        trigger_ref,
        turns_used_today,
    };

    // 1. Daily turn budget exhausted -> stop immediately without wasting verification CPU or turns.
    if turns_used_today >= goal.daily_turn_budget {
        let summary = format!(
            "Stopped: daily turn budget exhausted ({turns_used_today}/{} turns used today UTC).",
            goal.daily_turn_budget
        );
        return finish_without_run(state, &ctx, summary, false).await;
    }

    // 2. Checklist goals evaluate completion directly from current checklist state.
    if goal.kind == GoalKind::Checklist {
        let done = goal.checklist.iter().filter(|i| i.done).count();
        let total = goal.checklist.len();
        let summary = if total == 0 {
            "Checklist goal has no items yet.".to_string()
        } else {
            format!("Checklist snapshot: {done}/{total} complete.")
        };
        return finish_without_run(state, &ctx, summary, total > 0).await;
    }

    // 3. Numeric goals without a configured verify_suite evaluate existing hub-measured state.
    let Some(suite_name) = goal
        .verify_suite
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return finish_without_run(
            state,
            &ctx,
            "No verify_suite configured; evaluated current recorded metric.".to_string(),
            true,
        )
        .await;
    };

    start_numeric_suite_checkin(state, &ctx, suite_name).await
}

#[allow(clippy::too_many_arguments)]
async fn open_awaiting_checkin(
    state: &AppState,
    goal: &Goal,
    trigger_kind: GoalCheckinTrigger,
    trigger_ref: &str,
    turns_used_today: u32,
    target_sha: String,
    run_id: String,
    suite: VerifySuite,
) -> BridgeResult<Option<(GoalCheckin, Goal)>> {
    let short = target_sha[..8.min(target_sha.len())].to_string();
    let Some(checkin) = state
        .store
        .create_goal_checkin(CreateGoalCheckin {
            goal_id: goal.id.clone(),
            trigger_kind,
            trigger_ref: trigger_ref.to_string(),
            target_sha: Some(target_sha),
            verification_run_id: Some(run_id.clone()),
            expected_command: suite.command,
            turns_used_today,
            summary: format!(
                "Awaiting hub verification '{}' @ {short} (run {}).",
                suite.name,
                short_id(&run_id)
            ),
            skip_if_pending: true,
        })
        .await?
    else {
        return Ok(None);
    };

    // Guard against ultra-fast suites completing before `create_goal_checkin` committed.
    if let Ok(Some(run)) = state.store.get_verification_run(&run_id).await
        && run.state.is_terminal()
    {
        Box::pin(finalize_for_verification_run(state, &run)).await;
        if let Some(updated) = state
            .store
            .list_goal_checkins(&goal.id, 20)
            .await?
            .into_iter()
            .find(|c| c.id == checkin.id)
        {
            let latest_goal = state
                .store
                .get_goal(&goal.id)
                .await?
                .unwrap_or_else(|| goal.clone());
            return Ok(Some((updated, latest_goal)));
        }
    }

    Ok(Some((checkin, goal.clone())))
}

#[allow(clippy::too_many_arguments)]
async fn create_and_finalize_immediate(
    state: &AppState,
    goal: &Goal,
    trigger_kind: GoalCheckinTrigger,
    trigger_ref: &str,
    turns_used_today: u32,
    target_sha: Option<String>,
    run_id_on_create: Option<String>,
    parsed_metric: Option<f64>,
    run_id_on_finalize: Option<String>,
    expected_command: Vec<String>,
    evidence_summary: String,
    summary: String,
    allow_flat_increment: bool,
) -> BridgeResult<Option<(GoalCheckin, Goal)>> {
    let Some(created) = state
        .store
        .create_goal_checkin(CreateGoalCheckin {
            goal_id: goal.id.clone(),
            trigger_kind,
            trigger_ref: trigger_ref.to_string(),
            target_sha: target_sha.clone(),
            verification_run_id: run_id_on_create,
            expected_command,
            turns_used_today,
            summary: summary.clone(),
            skip_if_pending: true,
        })
        .await?
    else {
        return Ok(None);
    };

    let Some((finalized, updated_goal, fresh_ev)) = state
        .store
        .finalize_goal_checkin(FinalizeGoalCheckin {
            checkin_id: created.id,
            parsed_metric,
            verification_run_id: run_id_on_finalize,
            evidence_summary,
            expected_sha: target_sha,
            recorded_by: SYSTEM_AUTHOR_ID.to_string(),
            turns_used_today,
            summary,
            cancel: false,
            allow_flat_increment,
        })
        .await?
    else {
        return Ok(None);
    };

    if finalized.status == GoalCheckinStatus::Cancelled {
        return Ok(Some((finalized, updated_goal)));
    }
    let attached =
        post_checkin_round_and_decisions(state, &finalized, &updated_goal, fresh_ev.as_ref()).await;
    emit_checkin_goal_events(state, &attached, &updated_goal);
    Ok(Some((attached, updated_goal)))
}

async fn evaluate_run_outcome(
    state: &AppState,
    goal: &Goal,
    run: &VerificationRun,
) -> (Option<f64>, String, String, bool) {
    let short = &run.sha[..8.min(run.sha.len())];
    match run.state {
        VerificationState::Passed => {
            let goal_suite_matches = goal
                .verify_suite
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(&run.suite));
            let suite_matches = goal_suite_matches
                && configured_verify_suite(state, &goal.project_slug, &run.suite)
                    .await
                    .is_some_and(|suite| suite.command == run.command);
            if suite_matches {
                let parsed = parse_metric_from_log(
                    &run.log_tail,
                    goal.metric_name.as_deref(),
                    goal.metric_unit.as_deref(),
                );
                let (summary, ev_summary, allow_flat) =
                    describe_parsed_run_metric(goal, run, parsed);
                (parsed, ev_summary, summary, allow_flat)
            } else {
                (
                    None,
                    String::new(),
                    format!(
                        "Suite '{}' passed @ {short}, but goal verify_suite or suite argv changed before finalization; measurement ignored.",
                        run.suite
                    ),
                    false,
                )
            }
        }
        other => (
            None,
            String::new(),
            format!(
                "Verification suite '{}' finished with '{}' @ {short} (run {}){}.",
                run.suite,
                other,
                short_id(&run.id),
                run.exit_code
                    .map_or_else(String::new, |code| format!(" (exit {code})"))
            ),
            false,
        ),
    }
}

async fn finalize_for_verification_run(state: &AppState, run: &VerificationRun) {
    let Ok(pending) = state
        .store
        .list_pending_goal_checkins_for_run(&run.id)
        .await
    else {
        return;
    };
    for checkin in pending {
        let Ok(Some(goal)) = state.store.get_goal(&checkin.goal_id).await else {
            continue;
        };
        if !run.project_slug.eq_ignore_ascii_case(&goal.project_slug) {
            warn!(goal = %goal.id, run = %run.id, "ignoring cross-project verification run for goal check-in");
            continue;
        }
        if checkin
            .target_sha
            .as_deref()
            .is_some_and(|sha| !sha.eq_ignore_ascii_case(&run.sha))
        {
            warn!(goal = %goal.id, run = %run.id, "ignoring mismatched SHA verification run for goal check-in");
            continue;
        }

        let turns_used_today = compute_turns_used_today(state, &goal).await;
        let (parsed_metric, evidence_summary, summary, allow_flat) =
            evaluate_run_outcome(state, &goal, run).await;

        let result = state
            .store
            .finalize_goal_checkin(FinalizeGoalCheckin {
                checkin_id: checkin.id,
                parsed_metric,
                verification_run_id: Some(run.id.clone()),
                evidence_summary,
                expected_sha: Some(run.sha.clone()),
                recorded_by: SYSTEM_AUTHOR_ID.to_string(),
                turns_used_today,
                summary,
                cancel: false,
                allow_flat_increment: allow_flat,
            })
            .await;
        match result {
            Ok(Some((finalized, updated_goal, fresh_ev))) => {
                if finalized.status != GoalCheckinStatus::Cancelled {
                    let attached = post_checkin_round_and_decisions(
                        state,
                        &finalized,
                        &updated_goal,
                        fresh_ev.as_ref(),
                    )
                    .await;
                    emit_checkin_goal_events(state, &attached, &updated_goal);
                    Box::pin(maybe_followup_on_merge(state, &updated_goal, &attached)).await;
                }
            }
            Ok(None) => {}
            Err(err) => {
                warn!(goal = %goal.id, run = %run.id, error = %err, "failed to finalize goal check-in");
            }
        }
    }
}

/// If a linked PR (or task carrying a PR) merged while a check-in round was awaiting measurement,
/// immediately open a follow-up `on_merge` round so the newer default-branch tip is not lost.
async fn maybe_followup_on_merge(state: &AppState, goal: &Goal, finalized: &GoalCheckin) {
    if goal.status != GoalStatus::Active
        || goal.checkin_cadence != GoalCheckinCadence::OnMerge
        || is_dispatch_paused(state).await
    {
        return;
    }
    let Ok(items) = state
        .store
        .list_items(ItemFilter {
            project_slug: Some(goal.project_slug.clone()),
            ..Default::default()
        })
        .await
    else {
        return;
    };
    let items_by_id: BTreeMap<&str, &WorkItem> = items.iter().map(|i| (i.id.as_str(), i)).collect();
    let mut merged: Vec<&WorkItem> = items
        .iter()
        .filter(|item| {
            let parent = item
                .parent_id
                .as_deref()
                .and_then(|pid| items_by_id.get(pid).copied());
            item.status == ItemStatus::Merged
                && (item.kind == ItemKind::Pr || item.pr_number.is_some())
                && item_matches_goal_with_parent(goal, item, parent)
                && item.updated_at >= goal.created_at
        })
        .collect();
    if merged.is_empty() {
        return;
    }
    merged.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.id.cmp(&a.id))
    });

    let existing_refs: BTreeSet<String> = state
        .store
        .list_goal_checkins(&goal.id, 100)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|c| c.trigger_ref)
        .collect();

    let Some(candidate) = merged
        .into_iter()
        .find(|item| !existing_refs.contains(&merge_trigger_ref(item)))
    else {
        return;
    };

    if let Some(prev_sha) = finalized
        .target_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && goal.kind == GoalKind::Numeric
        && goal
            .verify_suite
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        && let Ok(tip_sha) = resolve_goal_default_branch_sha(state, &goal.project_slug).await
        && tip_sha.eq_ignore_ascii_case(prev_sha)
    {
        // The round that just finished already measured the commit tip containing this merge.
        return;
    }

    let trigger_ref = merge_trigger_ref(candidate);
    if let Err(err) = start_goal_checkin(
        state,
        goal,
        GoalCheckinTrigger::OnMerge,
        &trigger_ref,
        false,
    )
    .await
    {
        warn!(goal = %goal.id, pr = %candidate.id, error = %err, "follow-up on_merge goal check-in failed");
    }
}

async fn select_round_mentions(
    state: &AppState,
    checkin: &GoalCheckin,
    goal: &Goal,
    primary_channel: &str,
    paused: bool,
) -> Vec<String> {
    if primary_channel == FALLBACK_CHANNEL
        || checkin.status != GoalCheckinStatus::Completed
        || paused
        || checkin.turns_used_today >= checkin.daily_turn_budget
    {
        return Vec::new();
    }
    let agents = state.store.list_owner_agents().await.unwrap_or_default();
    let agent_settings = state
        .store
        .list_agent_dispatch_settings()
        .await
        .unwrap_or_default();
    let project_settings = state
        .store
        .list_project_dispatch_settings()
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|p| p.project_slug.eq_ignore_ascii_case(&goal.project_slug));
    select_checkin_agents_for_project(
        &agents,
        &goal.project_slug,
        &agent_settings,
        project_settings.as_ref(),
    )
}

async fn post_checkin_round_message(
    state: &AppState,
    checkin: &GoalCheckin,
    goal: &Goal,
    fresh_evidence: Option<&GoalEvidence>,
    attached_thread_id: Option<&str>,
    primary_channel: &str,
) -> (Option<GoalCheckin>, String) {
    let prev_completed_at = find_previous_completed_at(state, &goal.id, &checkin.id).await;
    let hypotheses = load_recent_hypotheses(state, &goal.id, prev_completed_at.as_deref()).await;
    let (linked_items, linked_milestones) = load_linked_entities(state, goal).await;
    let paused = is_dispatch_paused(state).await;
    let thread_mentions =
        select_round_mentions(state, checkin, goal, primary_channel, paused).await;

    let external_ref = Some(format!(
        "{GOAL_CHECKIN_EXTERNAL_REF_PREFIX}{}:round-{}",
        goal.id, checkin.round_number
    ));
    let make_msg = |channel: &str, channel_mentions: &[String]| {
        let mut body = render_checkin_message(
            goal,
            checkin,
            fresh_evidence,
            &hypotheses,
            &linked_items,
            &linked_milestones,
            channel_mentions,
            paused,
        );
        if channel == FALLBACK_CHANNEL && checkin.stop_reason.is_none() && !paused {
            body.push_str(
                "\n\n**Round note:** Posted to fallback #general because the goal check-in thread is unavailable or locked; no agents woken so turns stay within the goal's daily budget.",
            );
        }
        PostMessage {
            project_slug: goal.project_slug.clone(),
            channel: channel.to_string(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Goal Check-in".to_string()),
            author_role: Some(AgentRole::Agent),
            body,
            mentions: channel_mentions.to_vec(),
            source: MessageSource::System,
            external_ref: external_ref.clone(),
        }
    };

    let primary_mentions: &[String] = if primary_channel == FALLBACK_CHANNEL {
        &[]
    } else {
        &thread_mentions
    };
    match state
        .store
        .post_goal_checkin_message(
            &checkin.id,
            attached_thread_id,
            make_msg(primary_channel, primary_mentions),
        )
        .await
    {
        Ok((_msg, updated)) => (Some(updated), primary_channel.to_string()),
        Err(err) if primary_channel != FALLBACK_CHANNEL => {
            warn!(
                goal = %goal.id,
                round = checkin.round_number,
                channel = %primary_channel,
                error = %err,
                "failed to post goal check-in round to thread; retrying on #general without agent mentions"
            );
            match state
                .store
                .post_goal_checkin_message(
                    &checkin.id,
                    attached_thread_id,
                    make_msg(FALLBACK_CHANNEL, &[]),
                )
                .await
            {
                Ok((_msg, updated)) => (Some(updated), FALLBACK_CHANNEL.to_string()),
                Err(fb_err) => {
                    warn!(
                        goal = %goal.id,
                        round = checkin.round_number,
                        error = %fb_err,
                        "failed to post goal check-in round to fallback #general"
                    );
                    (None, FALLBACK_CHANNEL.to_string())
                }
            }
        }
        Err(err) => {
            warn!(goal = %goal.id, round = checkin.round_number, error = %err, "failed to post goal check-in round");
            (None, FALLBACK_CHANNEL.to_string())
        }
    }
}

pub(crate) async fn ensure_goal_tracking_thread(
    state: &AppState,
    goal: &Goal,
) -> BridgeResult<ForumThread> {
    let thread_req = CreateThread {
        project_slug: goal.project_slug.clone(),
        title: format!("Goal check-ins: {}", sanitize_title_plain(&goal.title, 120)),
        category: Some("goals".to_string()),
        body: build_goal_thread_body(goal),
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_model: None,
        tags: vec!["goal".to_string(), "check-in".to_string()],
        pinned: false,
    };
    let (thread, _) = state.store.ensure_goal_thread(&goal.id, thread_req).await?;
    Ok(thread)
}

async fn post_checkin_round_and_decisions(
    state: &AppState,
    checkin: &GoalCheckin,
    goal: &Goal,
    fresh_evidence: Option<&GoalEvidence>,
) -> GoalCheckin {
    let (attached_thread_id, primary_channel) = match ensure_goal_tracking_thread(state, goal).await
    {
        Ok(t) if !t.locked => {
            let ch = thread_channel(&t.id);
            (Some(t.id), ch)
        }
        Ok(t) => {
            warn!(goal = %goal.id, thread = %t.id, "goal check-in thread is locked; falling back to #general");
            (Some(t.id), FALLBACK_CHANNEL.to_string())
        }
        Err(err) => {
            warn!(goal = %goal.id, error = %err, "failed to ensure goal check-in thread; falling back to #general");
            (checkin.thread_id.clone(), FALLBACK_CHANNEL.to_string())
        }
    };

    let mut updated = checkin.clone();
    let card_channel = if updated.message_seq.is_some() {
        primary_channel
    } else {
        let (after_post, ch) = post_checkin_round_message(
            state,
            &updated,
            goal,
            fresh_evidence,
            attached_thread_id.as_deref(),
            &primary_channel,
        )
        .await;
        if let Some(c) = after_post {
            updated = c;
        }
        ch
    };

    if updated.thread_id.is_none()
        && let Some(ref tid) = attached_thread_id
        && let Ok(c) = state
            .store
            .attach_goal_checkin_message(&updated.id, Some(tid.as_str()), None, None)
            .await
    {
        updated = c;
    }

    if updated.decision_id.is_none()
        && let Some(did) = maybe_create_decision_card(state, goal, &updated, &card_channel).await
    {
        updated.decision_id = Some(did);
    }

    updated
}

fn emit_checkin_goal_events(state: &AppState, checkin: &GoalCheckin, goal: &Goal) {
    if checkin.regressed {
        state.store.emit_event(HubEvent::GoalEvent {
            project_slug: goal.project_slug.clone(),
            goal_id: goal.id.clone(),
            event_kind: "regressed".to_string(),
            payload: serde_json::json!({
                "checkin_id": checkin.id,
                "round_number": checkin.round_number,
                "previous_value": checkin.previous_value,
                "measured_value": checkin.measured_value,
                "delta": checkin.delta,
                "summary": checkin.summary,
            }),
        });
    }
    if checkin.stop_reason == Some(GoalStopReason::BudgetExhausted) {
        state.store.emit_event(HubEvent::GoalEvent {
            project_slug: goal.project_slug.clone(),
            goal_id: goal.id.clone(),
            event_kind: "budget_exhausted".to_string(),
            payload: serde_json::json!({
                "checkin_id": checkin.id,
                "round_number": checkin.round_number,
                "turns_used_today": checkin.turns_used_today,
                "daily_turn_budget": checkin.daily_turn_budget,
                "auto_resume_daily": goal.autonomy.auto_resume_daily,
                "summary": checkin.summary,
            }),
        });
    }
}

struct DecisionSpec {
    action_kind: &'static str,
    title: String,
    details: String,
    options: Vec<ApprovalOptionInput>,
}

fn build_budget_exhausted_spec(safe_title: &str, checkin: &GoalCheckin) -> DecisionSpec {
    DecisionSpec {
        action_kind: "goal_budget_exhausted",
        title: format!("Goal daily turn budget spent: {safe_title}"),
        details: format!(
            "Round {} stopped because {} / {} turns were used today (UTC). Goal is paused so no further turns are spent.\n\n{}",
            checkin.round_number,
            checkin.turns_used_today,
            checkin.daily_turn_budget,
            checkin.summary
        ),
        options: vec![
            opt(
                "Keep paused",
                "Leave paused until you resume or raise the daily turn budget in Goals.",
                true,
            ),
            opt(
                "Resume tomorrow",
                "No automatic change — reminder to resume manually after UTC midnight.",
                false,
            ),
            opt(
                "Raise budget",
                "No automatic change — update daily_turn_budget and resume in Goals.",
                false,
            ),
        ],
    }
}

fn build_decision_spec(goal: &Goal, checkin: &GoalCheckin) -> Option<DecisionSpec> {
    let safe_title = sanitize_title_plain(&goal.title, 80);
    if let Some(reason) = checkin.stop_reason {
        let (action_kind, title, details, options) = match reason {
            GoalStopReason::TargetMet => (
                "goal_met_signoff",
                format!("Goal target met: {safe_title}"),
                format!(
                    "Round {} reached target ({}). The goal is paused pending your sign-off — it is never marked `met` automatically.\n\n{}",
                    checkin.round_number,
                    format_value_opt(checkin.measured_value, goal.metric_unit.as_deref()),
                    checkin.summary
                ),
                vec![
                    opt("Mark met", "Sign off and mark this goal met.", true),
                    opt("Keep paused", "Leave paused without marking met.", false),
                    opt("Resume goal", "Set goal back to active.", false),
                ],
            ),
            GoalStopReason::BudgetExhausted => {
                return (!goal.autonomy.auto_resume_daily)
                    .then(|| build_budget_exhausted_spec(&safe_title, checkin));
            }
            GoalStopReason::FlatStreak => (
                "goal_stalled",
                format!("Goal stalled: {safe_title}"),
                format!(
                    "Round {} marked goal `stalled` after {} consecutive check-ins without improvement.\n\n{}",
                    checkin.round_number, checkin.flat_streak, checkin.summary
                ),
                vec![
                    opt("Keep stalled", "Leave halted until strategy changes.", true),
                    opt(
                        "Resume and pivot",
                        "Set goal back to active and reset the flat check-in streak.",
                        false,
                    ),
                    opt("Archive goal", "Archive this goal.", false),
                ],
            ),
        };
        return Some(DecisionSpec {
            action_kind,
            title,
            details,
            options,
        });
    }
    if checkin.regressed {
        return Some(DecisionSpec {
            action_kind: "goal_regression",
            title: format!("Goal metric regressed: {safe_title}"),
            details: format!(
                "Round {} recorded a regression from {} to {} (delta {}).\n\n{}",
                checkin.round_number,
                format_value_opt(checkin.previous_value, goal.metric_unit.as_deref()),
                format_value_opt(checkin.measured_value, goal.metric_unit.as_deref()),
                format_delta_opt(checkin.delta, goal.metric_unit.as_deref()),
                checkin.summary
            ),
            options: vec![
                opt(
                    "Keep active and investigate",
                    "Continue check-ins while investigating the regression.",
                    true,
                ),
                opt(
                    "Pause goal",
                    "Pause this goal until the regression is resolved.",
                    false,
                ),
            ],
        });
    }
    None
}

async fn apply_goal_decision(state: &AppState, approval: &ApprovalRequest) {
    if approval.requester_id != SYSTEM_AUTHOR_ID {
        return;
    }
    reconcile_goal_decision(state, &approval.id).await;
}

async fn maybe_create_decision_card(
    state: &AppState,
    goal: &Goal,
    checkin: &GoalCheckin,
    channel: &str,
) -> Option<String> {
    let spec = build_decision_spec(goal, checkin)?;
    let make_req = |ch: &str, post_message: bool| CreateApproval {
        project_slug: goal.project_slug.clone(),
        channel: ch.to_string(),
        requester_id: SYSTEM_AUTHOR_ID.to_string(),
        requester_role: Some(AgentRole::Admin),
        kind: ApprovalKind::Decision,
        action_kind: spec.action_kind.to_string(),
        title: spec.title.clone(),
        target: format!("goal:{}", goal.id),
        multi_select: false,
        min_selections: None,
        max_selections: None,
        allow_other: true,
        details: spec.details.clone(),
        options: spec.options.clone(),
        ttl_secs: Some(DECISION_TTL_SECS),
        post_message,
        source: MessageSource::System,
        session_run_id: None,
    };

    if let Ok(maybe_card_id) = state
        .store
        .ensure_goal_checkin_decision_card(&checkin.id, make_req(channel, true))
        .await
    {
        return maybe_card_id;
    }
    if channel != FALLBACK_CHANNEL
        && let Ok(maybe_card_id) = state
            .store
            .ensure_goal_checkin_decision_card(&checkin.id, make_req(FALLBACK_CHANNEL, true))
            .await
    {
        return maybe_card_id;
    }
    match state
        .store
        .ensure_goal_checkin_decision_card(&checkin.id, make_req(FALLBACK_CHANNEL, false))
        .await
    {
        Ok(maybe_card_id) => maybe_card_id,
        Err(err) => {
            warn!(goal = %goal.id, action_kind = spec.action_kind, error = %err, "failed to create goal decision card");
            None
        }
    }
}

fn opt(label: &str, description: &str, recommended: bool) -> ApprovalOptionInput {
    ApprovalOptionInput::Structured(ApprovalOptionSpec {
        label: label.to_string(),
        description: Some(description.to_string()),
        approves: None,
        recommended,
    })
}

pub(crate) async fn compute_turns_used_today(state: &AppState, goal: &Goal) -> u32 {
    let scopes = state
        .store
        .goal_scope_keys(&goal.id)
        .await
        .unwrap_or_default();
    if scopes.is_empty() {
        return 0;
    }
    let since = start_of_utc_day(now_utc());
    let count = state
        .store
        .count_daily_goal_turns(&goal.project_slug, scopes, &since)
        .await
        .unwrap_or(0);
    u32::try_from(count).unwrap_or(u32::MAX)
}

async fn configured_verify_suite(
    state: &AppState,
    project_slug: &str,
    suite_name: &str,
) -> Option<VerifySuite> {
    state
        .store
        .list_project_dispatch_settings()
        .await
        .ok()?
        .into_iter()
        .find(|s| s.project_slug.eq_ignore_ascii_case(project_slug))?
        .verify_suites?
        .into_iter()
        .find(|s| s.name.eq_ignore_ascii_case(suite_name))
}

fn extract_started_or_reused_run_id(val: &serde_json::Value) -> Option<String> {
    val["started"]
        .as_array()
        .and_then(|arr| arr.first())
        .or_else(|| val["reused"].as_array().and_then(|arr| arr.first()))
        .and_then(|entry| entry["id"].as_str())
        .map(ToString::to_string)
}

async fn find_previous_completed_at(
    state: &AppState,
    goal_id: &str,
    current_checkin_id: &str,
) -> Option<String> {
    state
        .store
        .list_goal_checkins(goal_id, 10)
        .await
        .ok()?
        .into_iter()
        .find(|c| {
            c.id != current_checkin_id
                && matches!(
                    c.status,
                    GoalCheckinStatus::Completed | GoalCheckinStatus::Stopped
                )
        })
        .and_then(|c| c.completed_at)
}

async fn load_recent_hypotheses(
    state: &AppState,
    goal_id: &str,
    since_iso: Option<&str>,
) -> Vec<GoalEvidence> {
    state
        .store
        .list_goal_evidence(goal_id, Some(GoalEvidenceSource::Hypothesis), 20)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|ev| since_iso.is_none_or(|since| ev.created_at.as_str() > since))
        .take(MAX_HYPOTHESES_IN_ROUND)
        .collect()
}

pub(crate) async fn load_linked_entities(
    state: &AppState,
    goal: &Goal,
) -> (Vec<WorkItem>, Vec<Milestone>) {
    let mut direct_item_ids = BTreeSet::new();
    let mut milestone_ids = BTreeSet::new();
    for link in &goal.links {
        match link.target_kind {
            GoalLinkKind::Item => {
                direct_item_ids.insert(link.target_id.clone());
            }
            GoalLinkKind::Milestone => {
                milestone_ids.insert(link.target_id.clone());
            }
            GoalLinkKind::Thread => {}
        }
    }

    let mut items = Vec::new();
    let mut seen_item_ids = BTreeSet::new();
    if !direct_item_ids.is_empty() || !milestone_ids.is_empty() {
        let project_items = state
            .store
            .list_items(ItemFilter {
                project_slug: Some(goal.project_slug.clone()),
                ..Default::default()
            })
            .await
            .unwrap_or_default();
        let root_ids: BTreeSet<String> = project_items
            .iter()
            .filter(|item| {
                direct_item_ids.contains(&item.id)
                    || item
                        .milestone_id
                        .as_deref()
                        .is_some_and(|mid| milestone_ids.contains(mid))
            })
            .map(|item| item.id.clone())
            .collect();
        for item in project_items {
            let matches = root_ids.contains(&item.id)
                || item
                    .parent_id
                    .as_deref()
                    .is_some_and(|pid| root_ids.contains(pid) || direct_item_ids.contains(pid));
            if matches && seen_item_ids.insert(item.id.clone()) {
                items.push(item);
            }
        }
        for id in &direct_item_ids {
            if !seen_item_ids.contains(id)
                && let Ok(Some(item)) = state.store.get_item(id).await
                && seen_item_ids.insert(item.id.clone())
            {
                items.push(item);
            }
        }
    }

    let milestones = if milestone_ids.is_empty() {
        Vec::new()
    } else {
        state
            .store
            .list_milestones(&goal.project_slug)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|m| milestone_ids.contains(&m.id))
            .collect()
    };
    (items, milestones)
}

/// Picks up to two dispatch-eligible registered agents from distinct model families (lead +
/// challenger), preferring agents that are explicitly dispatch-enabled for `project_slug`.
#[must_use]
pub(crate) fn select_checkin_agents_for_project(
    agents: &[AgentPresence],
    project_slug: &str,
    agent_settings: &[AgentDispatchSettings],
    project_settings: Option<&ProjectDispatchSettings>,
) -> Vec<String> {
    if project_settings.and_then(|p| p.enabled) == Some(false) {
        return Vec::new();
    }
    let project_allowed: Option<&[String]> = project_settings
        .and_then(|p| p.allowed_agents.as_deref())
        .filter(|list| !list.is_empty());

    let mut candidates: Vec<(&AgentPresence, bool)> = agents
        .iter()
        .filter_map(|a| {
            let id = a.agent_id.trim();
            let id_lower = id.to_ascii_lowercase();
            if id_lower.is_empty() || id_lower == SYSTEM_AUTHOR_ID || a.model.trim().is_empty() {
                return None;
            }
            if let Some(allowed) = project_allowed
                && !allowed.iter().any(|x| x.eq_ignore_ascii_case(id))
            {
                return None;
            }
            let setting = agent_settings
                .iter()
                .find(|s| s.agent_id.eq_ignore_ascii_case(id));
            if let Some(s) = setting {
                if s.enabled == Some(false) {
                    return None;
                }
                if !project_slug.is_empty()
                    && let Some(ref projs) = s.allowed_projects
                    && !projs.is_empty()
                    && !projs.iter().any(|p| p.eq_ignore_ascii_case(project_slug))
                {
                    return None;
                }
            }
            let dispatch_enabled = setting.is_some_and(|s| s.enabled == Some(true));
            Some((a, dispatch_enabled))
        })
        .collect();

    candidates.sort_by(|(a, a_en), (b, b_en)| {
        b_en.cmp(a_en)
            .then_with(|| b.online.cmp(&a.online))
            .then_with(|| b.last_seen_at.cmp(&a.last_seen_at))
            .then_with(|| a.agent_id.cmp(&b.agent_id))
    });
    let Some((lead, _)) = candidates.first() else {
        return Vec::new();
    };
    let lead_family = model_family(Some(&lead.model));
    let mut picked = vec![lead.agent_id.clone()];
    if let Some((challenger, _)) = candidates.iter().skip(1).find(|(a, _)| {
        !a.agent_id.eq_ignore_ascii_case(&lead.agent_id)
            && model_family(Some(&a.model)) != lead_family
    }) {
        picked.push(challenger.agent_id.clone());
    }
    picked
}

/// Picks up to two online/recent registered agents from distinct model families (lead + challenger).
#[cfg(test)]
#[must_use]
pub(crate) fn select_checkin_agents(agents: &[AgentPresence]) -> Vec<String> {
    select_checkin_agents_for_project(agents, "", &[], None)
}

fn append_evidence_section(
    body: &mut String,
    goal: &Goal,
    checkin: &GoalCheckin,
    fresh_evidence: Option<&GoalEvidence>,
) {
    let _ = write!(body, "\n\n**Evidence delta**\n");
    match goal.kind {
        GoalKind::Numeric => {
            let unit = goal.metric_unit.as_deref();
            let pct = goal
                .progress_pct
                .map_or_else(|| "—".to_string(), |p| format!("{p}%"));
            let scale = if goal.uses_log_scale { " (log)" } else { "" };
            let _ = writeln!(
                body,
                "- Baseline → Previous → Current → Target: {} → {} → {} → {} · Progress: {pct}{scale}",
                format_value_opt(checkin.baseline_value, unit),
                format_value_opt(checkin.previous_value, unit),
                format_value_opt(checkin.measured_value, unit),
                format_value_opt(goal.target_value, unit),
            );
            if let Some(d) = checkin.delta {
                let tag = if checkin.regressed {
                    " (regression)"
                } else {
                    ""
                };
                let _ = writeln!(body, "- Delta: {}{tag}", format_delta_opt(Some(d), unit));
            }
            if let Some(ev) = fresh_evidence {
                let short_sha = ev
                    .commit_sha
                    .as_deref()
                    .map_or("unknown", |s| &s[..8.min(s.len())]);
                let _ = writeln!(
                    body,
                    "- Recorded `hub_measured` evidence `{}` @ `{short_sha}`",
                    short_id(&ev.id)
                );
            }
        }
        GoalKind::Checklist => {
            let done = goal.checklist.iter().filter(|i| i.done).count();
            let total = goal.checklist.len();
            let pct = goal
                .progress_pct
                .map_or_else(|| "—".to_string(), |p| format!("{p}%"));
            let _ = writeln!(body, "- Checklist: {done}/{total} complete ({pct})");
            if let Some(d) = checkin.delta {
                let _ = writeln!(body, "- Delta: {d:+.0} item(s)");
            }
        }
    }
    let _ = writeln!(
        body,
        "- Budget: {}/{} turns today (UTC) · Flat check-ins: {}/{}",
        checkin.turns_used_today,
        checkin.daily_turn_budget,
        checkin.flat_streak,
        goal.stop_after_flat_checkins
    );
    let _ = write!(
        body,
        "- Measurement: {}",
        sanitize_untrusted_snippet(&checkin.summary, 280)
    );
}

fn append_blockers_section(body: &mut String, linked_items: &[WorkItem]) {
    let now = now_utc();
    let item_status_by_id: BTreeMap<&str, ItemStatus> = linked_items
        .iter()
        .map(|i| (i.id.as_str(), i.status))
        .collect();
    let mut blockers: Vec<String> = Vec::new();
    for item in linked_items {
        if matches!(item.status, ItemStatus::Merged | ItemStatus::Closed) {
            continue;
        }
        let label = format_item_label(item);
        if item.status == ItemStatus::Blocked {
            blockers.push(format!("- {label} — status `blocked`"));
        } else if !item.blocked_by.is_empty() {
            let open_deps = item
                .blocked_by
                .iter()
                .filter(|dep| {
                    item_status_by_id
                        .get(dep.as_str())
                        .is_none_or(|st| !matches!(st, ItemStatus::Merged | ItemStatus::Closed))
                })
                .count();
            if open_deps > 0 {
                blockers.push(format!("- {label} — waiting on {open_deps} blocker(s)"));
            }
        }
        if let Some(ref exp) = item.lease_expires_at
            && is_expired(exp, now).unwrap_or(false)
        {
            blockers.push(format!("- {label} — claim lease expired"));
        }
    }
    let _ = write!(body, "\n\n**Blockers ({})**\n", blockers.len());
    if blockers.is_empty() {
        body.push_str("- None flagged on linked tasks.");
        return;
    }
    for line in blockers.iter().take(MAX_BLOCKERS_IN_ROUND) {
        body.push_str(line);
        body.push('\n');
    }
    if blockers.len() > MAX_BLOCKERS_IN_ROUND {
        let _ = write!(
            body,
            "- …and {} more",
            blockers.len() - MAX_BLOCKERS_IN_ROUND
        );
    } else if body.ends_with('\n') {
        body.pop();
    }
}

fn append_links_and_hypotheses(
    body: &mut String,
    goal: &Goal,
    hypotheses: &[GoalEvidence],
    linked_items: &[WorkItem],
    linked_milestones: &[Milestone],
) {
    let _ = write!(body, "\n\n**Ideas & hypotheses ({})**\n", hypotheses.len());
    if hypotheses.is_empty() {
        body.push_str("- No new unverified hypotheses recorded since last round.");
    } else {
        for hyp in hypotheses {
            let val_txt = hyp.value.map_or_else(String::new, |v| {
                format!(" ({v}{})", unit_suffix(goal.metric_unit.as_deref()))
            });
            let safe_summary = sanitize_untrusted_snippet(&hyp.summary, 180);
            let safe_author = sanitize_title_plain(&hyp.recorded_by, 40);
            let _ = writeln!(
                body,
                "- `{safe_author}`{val_txt}: {safe_summary} _(hypothesis — does not move progress)_"
            );
        }
        if body.ends_with('\n') {
            body.pop();
        }
    }

    let total_links = linked_items.len() + linked_milestones.len();
    let _ = write!(body, "\n\n**Linked tasks ({total_links})**\n");
    if total_links == 0 {
        body.push_str("- None linked yet.");
        return;
    }
    for ms in linked_milestones {
        let _ = writeln!(
            body,
            "- Milestone {} — `{}` ({}/{} done)",
            sanitize_untrusted_snippet(&ms.title, 80),
            ms.status,
            ms.counts.done,
            ms.counts.total
        );
    }
    for item in linked_items.iter().take(MAX_LINKED_ITEMS_IN_ROUND) {
        let assignee = item.assignee_id.as_deref().map_or_else(String::new, |a| {
            format!(" · {}", sanitize_title_plain(a, 32))
        });
        let _ = writeln!(
            body,
            "- {} — `{}`{assignee}",
            format_item_label(item),
            item.status
        );
    }
    if linked_items.len() > MAX_LINKED_ITEMS_IN_ROUND {
        let _ = writeln!(
            body,
            "- …and {} more item(s)",
            linked_items.len() - MAX_LINKED_ITEMS_IN_ROUND
        );
    }
    if body.ends_with('\n') {
        body.pop();
    }
}

/// Renders the operator's `steering_focus` directive section when present and non-empty.
#[must_use]
pub(crate) fn format_steering_focus_section(goal: &Goal) -> Option<String> {
    let focus = goal.steering_focus.as_deref()?.trim();
    if focus.is_empty() {
        return None;
    }
    Some(format!(
        "**Current Goal Focus (operator directive):**\n{}",
        sanitize_untrusted_snippet(focus, MAX_GOAL_STEERING_FOCUS_CHARS)
    ))
}

/// Renders the structured check-in round message posted in the goal's thread.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub(crate) fn render_checkin_message(
    goal: &Goal,
    checkin: &GoalCheckin,
    fresh_evidence: Option<&GoalEvidence>,
    hypotheses: &[GoalEvidence],
    linked_items: &[WorkItem],
    linked_milestones: &[Milestone],
    mentions: &[String],
    global_paused: bool,
) -> String {
    let safe_title = sanitize_untrusted_snippet(&goal.title, 120);
    let stop_badge = match checkin.stop_reason {
        Some(GoalStopReason::TargetMet) => " · STOPPED (target met — awaiting sign-off)",
        Some(GoalStopReason::BudgetExhausted) => " · STOPPED (daily turn budget exhausted)",
        Some(GoalStopReason::FlatStreak) => " · STOPPED (stalled after flat check-ins)",
        None if checkin.regressed => " · REGRESSION DETECTED",
        None => "",
    };
    let mut body = format!(
        "[Goal Check-in: Round {}] {safe_title}{stop_badge}",
        checkin.round_number
    );
    if let Some(focus_section) = format_steering_focus_section(goal) {
        let _ = write!(body, "\n\n{focus_section}");
    }
    append_evidence_section(&mut body, goal, checkin, fresh_evidence);
    append_blockers_section(&mut body, linked_items);
    append_links_and_hypotheses(&mut body, goal, hypotheses, linked_items, linked_milestones);

    if let Some(reason) = checkin.stop_reason {
        if reason == GoalStopReason::BudgetExhausted && goal.autonomy.auto_resume_daily {
            body.push_str(
                "\n\n**Round closed:** Goal paused for today (`budget_exhausted`). Auto-resume daily is enabled — will automatically resume at UTC 00:00.",
            );
        } else {
            let _ = write!(
                body,
                "\n\n**Round closed:** Goal stopped (`{reason}`). No agents woken; review the decision card below."
            );
        }
    } else if global_paused {
        body.push_str("\n\n**Round note:** Global dispatch is paused; no agents woken.");
    } else if !mentions.is_empty() {
        let pings: Vec<String> = mentions.iter().map(|m| format!("@{m}")).collect();
        let _ = write!(
            body,
            "\n\n**Structured check-in (read-only wakeup):** {} — file one concise report covering (1) evidence delta, (2) blockers, (3) ideas/hypotheses, and (4) concrete next tasks (create `ready` work items with `bridge_item_create` and link them with `bridge_goal_link` if actionable work is missing). No free-form back-and-forth.",
            pings.join(", ")
        );
    }
    body
}

fn build_goal_thread_body(goal: &Goal) -> String {
    let mut out = format!(
        "Dedicated structured check-in thread for goal **{}** (`{}`).",
        sanitize_title_plain(&goal.title, 120),
        goal.id
    );
    if !goal.statement.trim().is_empty() {
        let _ = write!(out, "\n\n{}", goal.statement.trim());
    }
    let _ = write!(
        out,
        "\n\n- Kind: `{}`\n- Daily turn budget: {}\n- Flat check-ins before stall: {}\n- Cadence: `{}`",
        goal.kind, goal.daily_turn_budget, goal.stop_after_flat_checkins, goal.checkin_cadence
    );
    if let Some(ref suite) = goal.verify_suite {
        let _ = write!(out, "\n- Verification suite: `{suite}`");
    }
    out
}

pub(crate) fn sanitize_title_plain(raw: &str, max_chars: usize) -> String {
    let single = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let defanged = single.replace('@', "@\u{200B}").replace('`', "'");
    if defanged.chars().count() > max_chars {
        let mut s: String = defanged.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        defanged
    }
}

fn format_item_label(item: &WorkItem) -> String {
    let safe_title = sanitize_untrusted_snippet(&item.title, 80);
    item.pr_number.map_or_else(
        || format!("`{}` {safe_title}", short_id(&item.id)),
        |n| format!("**PR #{n}** {safe_title}"),
    )
}

fn unit_suffix(unit: Option<&str>) -> String {
    unit.map(str::trim)
        .filter(|u| !u.is_empty())
        .map_or_else(String::new, |u| format!(" {u}"))
}

fn format_value_opt(val: Option<f64>, unit: Option<&str>) -> String {
    val.map_or_else(|| "—".to_string(), |v| format!("{v}{}", unit_suffix(unit)))
}

fn format_delta_opt(delta: Option<f64>, unit: Option<&str>) -> String {
    delta.map_or_else(
        || "—".to_string(),
        |d| format!("{d:+}{}", unit_suffix(unit)),
    )
}

fn short_id(id: &str) -> &str {
    &id[..8.min(id.len())]
}

pub(crate) async fn is_dispatch_paused(state: &AppState) -> bool {
    state
        .store
        .get_dispatch_control()
        .await
        .is_ok_and(|c| c.paused)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::too_many_lines, clippy::panic)]

    use super::*;
    use bridge_core::GoalDirection;

    fn agent(id: &str, model: &str, online: bool, last_seen_at: &str) -> AgentPresence {
        AgentPresence {
            agent_id: id.to_string(),
            display_name: id.to_string(),
            model: model.to_string(),
            environment: "mac".to_string(),
            capabilities: Vec::new(),
            avatar_url: None,
            online,
            last_seen_at: last_seen_at.to_string(),
        }
    }

    #[test]
    fn select_checkin_agents_prefers_two_distinct_model_families() {
        let agents = vec![
            agent("bridge", "system", true, "2026-12-28T00:00:00Z"),
            agent("opus-mac", "claude-opus-5.6", true, "2026-12-28T00:00:02Z"),
            agent(
                "sonnet-mac",
                "claude-sonnet-5.6",
                true,
                "2026-12-28T00:00:01Z",
            ),
            agent(
                "neon-mac",
                "gemini-neon-high",
                false,
                "2026-12-27T23:59:00Z",
            ),
        ];
        assert_eq!(select_checkin_agents(&agents), vec!["opus-mac", "neon-mac"]);
    }

    #[test]
    fn select_checkin_agents_for_project_filters_and_prefers_dispatch_enabled() {
        let agents = vec![
            agent(
                "disabled-claude",
                "claude-opus-5.6",
                true,
                "2026-12-28T00:00:09Z",
            ),
            agent(
                "other-proj-gemini",
                "gemini-neon-high",
                true,
                "2026-12-28T00:00:08Z",
            ),
            agent(
                "unconfigured-claude",
                "claude-opus-5.6",
                true,
                "2026-12-28T00:00:07Z",
            ),
            agent(
                "enabled-claude",
                "claude-sonnet-5.6",
                false,
                "2026-12-28T00:00:01Z",
            ),
            agent(
                "enabled-gemini",
                "gemini-neon-high",
                true,
                "2026-12-28T00:00:02Z",
            ),
        ];
        let agent_settings = vec![
            AgentDispatchSettings {
                agent_id: "disabled-claude".into(),
                enabled: Some(false),
                ..Default::default()
            },
            AgentDispatchSettings {
                agent_id: "other-proj-gemini".into(),
                enabled: Some(true),
                allowed_projects: Some(vec!["other".into()]),
                ..Default::default()
            },
            AgentDispatchSettings {
                agent_id: "enabled-claude".into(),
                enabled: Some(true),
                allowed_projects: Some(vec!["bridge".into()]),
                ..Default::default()
            },
            AgentDispatchSettings {
                agent_id: "enabled-gemini".into(),
                enabled: Some(true),
                ..Default::default()
            },
        ];
        let picked = select_checkin_agents_for_project(&agents, "bridge", &agent_settings, None);
        assert_eq!(picked, vec!["enabled-gemini", "enabled-claude"]);

        let restricted_proj = ProjectDispatchSettings {
            project_slug: "bridge".into(),
            enabled: Some(true),
            allowed_agents: Some(vec!["enabled-claude".into()]),
            ..Default::default()
        };
        assert_eq!(
            select_checkin_agents_for_project(
                &agents,
                "bridge",
                &agent_settings,
                Some(&restricted_proj)
            ),
            vec!["enabled-claude"]
        );

        let paused_proj = ProjectDispatchSettings {
            project_slug: "bridge".into(),
            enabled: Some(false),
            ..Default::default()
        };
        assert_eq!(
            select_checkin_agents_for_project(
                &agents,
                "bridge",
                &agent_settings,
                Some(&paused_proj)
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn resolve_goal_decision_transition_maps_actionable_choices_only() {
        assert_eq!(
            resolve_goal_decision_transition("goal_met_signoff", "Mark met"),
            Some((GoalStatus::Paused, GoalStatus::Met))
        );
        assert_eq!(
            resolve_goal_decision_transition("goal_met_signoff", "Resume goal"),
            Some((GoalStatus::Paused, GoalStatus::Active))
        );
        assert_eq!(
            resolve_goal_decision_transition("goal_met_signoff", "Keep paused"),
            None
        );
        assert_eq!(
            resolve_goal_decision_transition("goal_stalled", "Resume and pivot"),
            Some((GoalStatus::Stalled, GoalStatus::Active))
        );
        assert_eq!(
            resolve_goal_decision_transition("goal_stalled", "Archive goal"),
            Some((GoalStatus::Stalled, GoalStatus::Archived))
        );
        assert_eq!(
            resolve_goal_decision_transition("goal_regression", "Pause goal"),
            Some((GoalStatus::Active, GoalStatus::Paused))
        );
        assert_eq!(
            resolve_goal_decision_transition("goal_budget_exhausted", "Resume tomorrow"),
            None
        );
    }

    #[test]
    fn render_checkin_message_defangs_mentions_and_silences_when_stopped() {
        let goal = Goal {
            id: "11111111-2222-3333-4444-555555555555".to_string(),
            project_slug: "bridge".to_string(),
            title: "Cut @all latency".to_string(),
            statement: "Speed up MCP".to_string(),
            kind: GoalKind::Numeric,
            status: GoalStatus::Stalled,
            metric_name: Some("p95".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".to_string()),
            baseline_value: Some(420.0),
            current_value: Some(200.0),
            target_value: Some(10.0),
            checklist: Vec::new(),
            daily_turn_budget: 10,
            checkin_cadence: GoalCheckinCadence::Every6h,
            stop_after_flat_checkins: 3,
            thread_id: Some("t-1".to_string()),
            autonomy: bridge_core::GoalAutonomy::default(),
            paused_reason: None,
            paused_at: None,
            steering_focus: None,
            turns_used_today: 0,
            turns_by_agent: std::collections::BTreeMap::new(),
            created_by: "zane".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
            progress_pct: Some(20),
            uses_log_scale: true,
            links: Vec::new(),
        };
        let checkin = GoalCheckin {
            id: "c-1".to_string(),
            goal_id: goal.id.clone(),
            project_slug: "bridge".to_string(),
            round_number: 4,
            trigger_kind: GoalCheckinTrigger::Schedule,
            trigger_ref: "sched:1".to_string(),
            thread_id: Some("t-1".to_string()),
            message_seq: None,
            status: GoalCheckinStatus::Stopped,
            target_sha: None,
            verification_run_id: None,
            evidence_id: None,
            baseline_value: Some(420.0),
            previous_value: Some(200.0),
            measured_value: Some(200.0),
            delta: Some(0.0),
            flat_streak: 3,
            turns_used_today: 4,
            daily_turn_budget: 10,
            regressed: false,
            stop_reason: Some(GoalStopReason::FlatStreak),
            decision_id: None,
            decision_applied_at: None,
            summary: "No improvement".to_string(),
            created_at: String::new(),
            completed_at: None,
        };
        let hyp = GoalEvidence {
            id: "h-1".to_string(),
            goal_id: goal.id.clone(),
            project_slug: "bridge".to_string(),
            source: GoalEvidenceSource::Hypothesis,
            value: Some(50.0),
            verification_run_id: None,
            commit_sha: None,
            attachment_id: None,
            summary: "Try @opus-mac batching".to_string(),
            recorded_by: "neon-mac".to_string(),
            created_at: "2026-12-28T00:00:00Z".to_string(),
        };
        let rendered = render_checkin_message(
            &goal,
            &checkin,
            None,
            &[hyp],
            &[],
            &[],
            &["opus-mac".to_string()],
            false,
        );
        assert!(rendered.contains("STOPPED (stalled after flat check-ins)"));
        assert!(rendered.contains("**Evidence delta**"));
        assert!(rendered.contains("**Blockers (0)**"));
        assert!(rendered.contains("**Ideas & hypotheses (1)**"));
        assert!(rendered.contains("**Linked tasks (0)**"));
        assert!(!rendered.contains("@all"));
        assert!(!rendered.contains("@opus-mac"));
        assert!(rendered.contains("No agents woken"));
    }

    struct TempGitRepo(std::path::PathBuf);

    impl Drop for TempGitRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn make_temp_repo(tag: &str, metric_line: &str) -> TempGitRepo {
        let dir = std::env::temp_dir().join(format!(
            "bridge-goal-checkin-unit-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let repo = TempGitRepo(dir.canonicalize().unwrap());
        run_git(&repo.0, &["init", "--quiet", "-b", "main"]);
        std::fs::write(repo.0.join("metric.txt"), format!("{metric_line}\n")).unwrap();
        run_git(&repo.0, &["add", "metric.txt"]);
        run_git(&repo.0, &["commit", "--quiet", "-m", "init"]);
        repo
    }

    async fn spawn_in_process_state(
        repo: &std::path::Path,
        start_worker: bool,
    ) -> (
        AppState,
        watch::Sender<bool>,
        Option<tokio::task::JoinHandle<()>>,
    ) {
        use crate::{
            AuthConfig, BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeHooks,
            GitHubBridgeStatus,
        };
        use bridge_connectors::{CommandRunner, GitHubBridge, SystemGhRunner};
        use bridge_core::{BridgeStore, ProjectDispatchSettingsPatch, UpsertProject, VerifySuite};
        use bridge_store::SqliteStore;
        use std::sync::Arc;

        let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory().unwrap());
        let gh_bridge = Arc::new(GitHubBridge::new(
            Arc::clone(&store),
            Arc::new(SystemGhRunner) as Arc<dyn CommandRunner>,
        ));
        let bridges = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: false,
                connected: false,
                repo: None,
                last_sync_at: None,
                error: None,
                main_checks: None,
            },
            DiscordBridgeStatus::default(),
        );
        let build_leases = Arc::new(crate::build_lease::BuildLeaseService::new_for_test(
            8, 15.0, 0.0,
        ));
        let hooks = Arc::new(
            GitHubBridgeHooks::new(Arc::clone(&store), gh_bridge, None, bridges.clone())
                .with_build_leases(Arc::clone(&build_leases)),
        );
        let state = AppState::new(
            Arc::clone(&store),
            hooks,
            AuthConfig::fail_closed(),
            bridges,
            "http://127.0.0.1:0".to_string(),
        )
        .with_build_leases(build_leases);
        store
            .upsert_project(UpsertProject {
                slug: "bridge".into(),
                name: "Bridge".into(),
                repo: None,
                default_branch: Some("main".into()),
                goal: None,
                codepaths: Some(vec![repo.display().to_string()]),
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .unwrap();
        store
            .patch_project_dispatch_settings(
                "bridge",
                ProjectDispatchSettingsPatch {
                    enabled: Some(Some(true)),
                    verify_suites: Some(Some(vec![VerifySuite {
                        name: "bench".into(),
                        command: vec!["cat".into(), "metric.txt".into()],
                        timeout_secs: Some(15),
                        required: false,
                        paths: Vec::new(),
                        env: BTreeMap::new(),
                        link_paths: Vec::new(),
                        npm_dirs: Vec::new(),
                    }])),
                    ..Default::default()
                },
                "zane",
            )
            .await
            .unwrap();
        let (tx, rx) = watch::channel(false);
        let handle = if start_worker {
            let ws = state.clone();
            Some(tokio::spawn(async move {
                run_goal_checkin_worker(ws, rx).await;
            }))
        } else {
            None
        };
        (state, tx, handle)
    }

    async fn wait_checkin_done(state: &AppState, goal_id: &str, checkin_id: &str) -> GoalCheckin {
        for _ in 0..200 {
            if let Some(c) = state
                .store
                .list_goal_checkins(goal_id, 20)
                .await
                .unwrap()
                .into_iter()
                .find(|c| c.id == checkin_id)
                && c.status != GoalCheckinStatus::AwaitingMeasurement
            {
                let needs_card = c.stop_reason.is_some() || c.regressed;
                if c.message_seq.is_some() && (!needs_card || c.decision_id.is_some()) {
                    return c;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for check-in {checkin_id}");
    }

    async fn create_active_numeric_goal(state: &AppState, target: f64) -> Goal {
        state
            .store
            .create_goal(bridge_core::CreateGoal {
                project_slug: "bridge".into(),
                title: "Perf target".into(),
                statement: String::new(),
                kind: GoalKind::Numeric,
                status: Some(GoalStatus::Active),
                metric_name: Some("p95 latency".into()),
                metric_unit: Some("ms".into()),
                direction: Some(GoalDirection::Lower),
                verify_suite: Some("bench".into()),
                baseline_value: None,
                target_value: Some(target),
                checklist: Vec::new(),
                daily_turn_budget: Some(10),
                checkin_cadence: Some(GoalCheckinCadence::Manual),
                stop_after_flat_checkins: Some(3),
                thread_id: None,
                created_by: "zane".into(),
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn worker_blocks_stale_signoff_target_changed_and_older_regression_cards() {
        let repo = make_temp_repo("stale", "BRIDGE_METRIC: 5 ms");
        let (state, tx, handle) = spawn_in_process_state(&repo.0, true).await;
        let goal = create_active_numeric_goal(&state, 10.0).await;

        // Exact repro: 10ms target -> round 1 5ms pauses & opens sign-off card1.
        let (c1, _) = trigger_goal_checkin_now(&state, &goal.id, "zane")
            .await
            .unwrap();
        let c1 = wait_checkin_done(&state, &goal.id, &c1.id).await;
        let card1 = c1.decision_id.clone().unwrap();
        assert_eq!(
            state
                .store
                .get_goal(&goal.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            GoalStatus::Paused
        );

        // Resume in Goals -> card1 is cancelled; round 2 measures 900ms; pause again.
        state
            .store
            .update_goal(
                &goal.id,
                bridge_core::UpdateGoal {
                    status: Some(GoalStatus::Active),
                    ..Default::default()
                },
                "zane",
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            state
                .store
                .get_approval(&card1)
                .await
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Cancelled
        );

        std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 900 ms\n").unwrap();
        run_git(&repo.0, &["commit", "--quiet", "-am", "900ms"]);
        let (c2, _) = trigger_goal_checkin_now(&state, &goal.id, "zane")
            .await
            .unwrap();
        wait_checkin_done(&state, &goal.id, &c2.id).await;
        state
            .store
            .update_goal(
                &goal.id,
                bridge_core::UpdateGoal {
                    status: Some(GoalStatus::Paused),
                    ..Default::default()
                },
                "zane",
                true,
            )
            .await
            .unwrap();
        let err = state
            .store
            .decide_approval(bridge_core::DecideApproval {
                approval_id: card1.clone(),
                decision: "Mark met".into(),
                selected_options: vec!["Mark met".into()],
                other_text: None,
                allowed_command: None,
                note: None,
                decided_by: "zane".into(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, BridgeError::Conflict(_)));
        let g = state.store.get_goal(&goal.id).await.unwrap().unwrap();
        assert_eq!(g.status, GoalStatus::Paused);
        assert_eq!(g.current_value, Some(900.0));

        // Tighten target while paused -> Mark met must re-check goal_target_met.
        state
            .store
            .update_goal(
                &goal.id,
                bridge_core::UpdateGoal {
                    status: Some(GoalStatus::Active),
                    ..Default::default()
                },
                "zane",
                true,
            )
            .await
            .unwrap();
        std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 5 ms\n").unwrap();
        run_git(&repo.0, &["commit", "--quiet", "-am", "5ms"]);
        let (c3, _) = trigger_goal_checkin_now(&state, &goal.id, "zane")
            .await
            .unwrap();
        let c3 = wait_checkin_done(&state, &goal.id, &c3.id).await;
        let card3 = c3.decision_id.clone().unwrap();
        state
            .store
            .update_goal(
                &goal.id,
                bridge_core::UpdateGoal {
                    target_value: Some(2.0),
                    ..Default::default()
                },
                "zane",
                true,
            )
            .await
            .unwrap();
        state
            .store
            .decide_approval(bridge_core::DecideApproval {
                approval_id: card3.clone(),
                decision: "Mark met".into(),
                selected_options: vec!["Mark met".into()],
                other_text: None,
                allowed_command: None,
                note: None,
                decided_by: "zane".into(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
            })
            .await
            .unwrap();
        for _ in 0..50 {
            if state
                .store
                .list_goal_checkins(&goal.id, 10)
                .await
                .unwrap()
                .iter()
                .any(|c| {
                    c.decision_id.as_deref() == Some(&card3) && c.decision_applied_at.is_some()
                })
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            state
                .store
                .get_goal(&goal.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            GoalStatus::Paused
        );

        // Newer regression card cancels older regression card; older card after newer round is ignored.
        state
            .store
            .update_goal(
                &goal.id,
                bridge_core::UpdateGoal {
                    status: Some(GoalStatus::Active),
                    ..Default::default()
                },
                "zane",
                true,
            )
            .await
            .unwrap();
        std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 50 ms\n").unwrap();
        run_git(&repo.0, &["commit", "--quiet", "-am", "50ms"]);
        let (c4, _) = trigger_goal_checkin_now(&state, &goal.id, "zane")
            .await
            .unwrap();
        let c4 = wait_checkin_done(&state, &goal.id, &c4.id).await;
        let card4 = c4.decision_id.clone().unwrap();

        std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 120 ms\n").unwrap();
        run_git(&repo.0, &["commit", "--quiet", "-am", "120ms"]);
        let (c5, _) = trigger_goal_checkin_now(&state, &goal.id, "zane")
            .await
            .unwrap();
        let c5 = wait_checkin_done(&state, &goal.id, &c5.id).await;
        let card5 = c5.decision_id.clone().unwrap();
        assert_eq!(
            state
                .store
                .get_approval(&card4)
                .await
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Cancelled
        );

        std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 40 ms\n").unwrap();
        run_git(&repo.0, &["commit", "--quiet", "-am", "40ms"]);
        let (c6, _) = trigger_goal_checkin_now(&state, &goal.id, "zane")
            .await
            .unwrap();
        wait_checkin_done(&state, &goal.id, &c6.id).await;
        assert_eq!(
            state
                .store
                .get_approval(&card5)
                .await
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Cancelled
        );
        let err = state
            .store
            .decide_approval(bridge_core::DecideApproval {
                approval_id: card5.clone(),
                decision: "Pause goal".into(),
                selected_options: vec!["Pause goal".into()],
                other_text: None,
                allowed_command: None,
                note: None,
                decided_by: "zane".into(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, BridgeError::Conflict(_)));
        assert_eq!(
            state
                .store
                .get_goal(&goal.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            GoalStatus::Active
        );

        let _ = tx.send(true);
        if let Some(h) = handle {
            let _ = h.await;
        }
    }

    async fn probe_set_status(state: &AppState, goal_id: &str, status: GoalStatus) {
        state
            .store
            .update_goal(
                goal_id,
                bridge_core::UpdateGoal {
                    status: Some(status),
                    ..Default::default()
                },
                "zane",
                true,
            )
            .await
            .unwrap();
    }

    async fn probe_slow_suite(state: &AppState) {
        state
            .store
            .patch_project_dispatch_settings(
                "bridge",
                bridge_core::ProjectDispatchSettingsPatch {
                    verify_suites: Some(Some(vec![VerifySuite {
                        name: "bench".into(),
                        command: vec!["sh".into(), "-c".into(), "sleep 1; cat metric.txt".into()],
                        timeout_secs: Some(15),
                        required: false,
                        paths: Vec::new(),
                        env: BTreeMap::new(),
                        link_paths: Vec::new(),
                        npm_dirs: Vec::new(),
                    }])),
                    ..Default::default()
                },
                "zane",
            )
            .await
            .unwrap();
    }

    /// Pausing and resuming while a round is measuring must not kill that round's card.
    #[tokio::test]
    async fn probe_signoff_works_after_pause_and_resume_during_pending_round() {
        let repo = make_temp_repo("probe-pending", "BRIDGE_METRIC: 5 ms");
        let (state, tx, handle) = spawn_in_process_state(&repo.0, true).await;
        probe_slow_suite(&state).await;
        let goal = create_active_numeric_goal(&state, 10.0).await;

        let (c1, _) = trigger_goal_checkin_now(&state, &goal.id, "zane")
            .await
            .unwrap();
        assert_eq!(c1.status, GoalCheckinStatus::AwaitingMeasurement);
        probe_set_status(&state, &goal.id, GoalStatus::Paused).await;
        probe_set_status(&state, &goal.id, GoalStatus::Active).await;

        let c1 = wait_checkin_done(&state, &goal.id, &c1.id).await;
        assert_eq!(c1.stop_reason, Some(GoalStopReason::TargetMet));
        let card = c1.decision_id.clone().unwrap();
        state
            .store
            .decide_approval(bridge_core::DecideApproval {
                approval_id: card,
                decision: "Mark met".into(),
                selected_options: vec!["Mark met".into()],
                other_text: None,
                allowed_command: None,
                note: None,
                decided_by: "zane".into(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
            })
            .await
            .unwrap();
        for _ in 0..50 {
            let row = state
                .store
                .list_goal_checkins(&goal.id, 1)
                .await
                .unwrap()
                .remove(0);
            if row.decision_applied_at.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let g = state.store.get_goal(&goal.id).await.unwrap().unwrap();
        let _ = tx.send(true);
        if let Some(h) = handle {
            let _ = h.await;
        }
        assert_eq!(g.status, GoalStatus::Met);
    }

    /// Recovering an older round's missing card must not cancel the latest round's live card,
    /// and the sweep query must exclude superseded/reset rounds from missing-card retries.
    #[tokio::test]
    async fn probe_recovering_older_round_keeps_latest_card() {
        let repo = make_temp_repo("probe-older", "BRIDGE_METRIC: 50 ms");
        let (state, _tx, _) = spawn_in_process_state(&repo.0, false).await;
        let goal = create_active_numeric_goal(&state, 10.0).await;

        // Two finalized rounds whose cards were never opened (hub stopped after finalizing).
        let mut rounds = Vec::new();
        for n in 1..=2 {
            let created = state
                .store
                .create_goal_checkin(CreateGoalCheckin {
                    goal_id: goal.id.clone(),
                    trigger_kind: GoalCheckinTrigger::Manual,
                    trigger_ref: format!("probe:{n}"),
                    target_sha: None,
                    verification_run_id: None,
                    expected_command: Vec::new(),
                    turns_used_today: 10,
                    summary: String::new(),
                    skip_if_pending: true,
                })
                .await
                .unwrap()
                .unwrap();
            let (done, g, _) = state
                .store
                .finalize_goal_checkin(FinalizeGoalCheckin {
                    checkin_id: created.id,
                    parsed_metric: None,
                    verification_run_id: None,
                    evidence_summary: String::new(),
                    expected_sha: None,
                    recorded_by: SYSTEM_AUTHOR_ID.to_string(),
                    turns_used_today: 10,
                    summary: String::new(),
                    cancel: false,
                    allow_flat_increment: false,
                })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(done.stop_reason, Some(GoalStopReason::BudgetExhausted));
            if n == 1 {
                probe_set_status(&state, &goal.id, GoalStatus::Active).await;
            }
            rounds.push((done, g));
        }

        // Round 2 opens its card first; the sweep then recovers round 1 (posts round 1's missing
        // message, but must NOT create a stale card for round 1 or cancel round 2's live card).
        let (r2, g2) = &rounds[1];
        let latest = post_checkin_round_and_decisions(&state, r2, g2, None).await;
        let latest_card = latest.decision_id.unwrap();
        let older_after = post_checkin_round_and_decisions(&state, &rounds[0].0, g2, None).await;
        assert!(
            older_after.message_seq.is_some(),
            "older round's missing message should still be posted"
        );
        assert!(
            older_after.decision_id.is_none(),
            "older superseded round must not open a stale decision card"
        );

        let card = state
            .store
            .get_approval(&latest_card)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card.state, ApprovalState::Pending);

        // Neither round 1 (superseded, message posted, no card) nor round 2 (message + card set)
        // should be returned by list_unposted_finalized_goal_checkins.
        let unposted = state
            .store
            .list_unposted_finalized_goal_checkins(0)
            .await
            .unwrap();
        assert!(
            unposted.is_empty(),
            "superseded round without decision_id must not spin in unposted sweep: {unposted:?}"
        );
    }

    #[tokio::test]
    async fn sweep_reconciles_missed_decision_and_fallback_omits_mentions_and_prefix_reserved() {
        let repo = make_temp_repo("sweep-fb", "BRIDGE_METRIC: 100 ms");
        // No live worker running during the first phase -> tests sweep reconciliation directly.
        let (state, tx, _) = spawn_in_process_state(&repo.0, false).await;

        for (id, model) in [
            ("opus-mac", "claude-opus-5.6"),
            ("neon-mac", "gemini-neon-high"),
        ] {
            state
                .store
                .register_agent(bridge_core::RegisterAgent {
                    agent_id: id.into(),
                    display_name: id.into(),
                    model: model.into(),
                    environment: "mac".into(),
                    capabilities: Vec::new(),
                    avatar_url: None,
                })
                .await
                .unwrap();
            state
                .store
                .upsert_agent_dispatch_settings(
                    AgentDispatchSettings {
                        agent_id: id.into(),
                        enabled: Some(true),
                        ..Default::default()
                    },
                    "zane",
                )
                .await
                .unwrap();
        }

        let goal = create_active_numeric_goal(&state, 10.0).await;
        let reserved = format!("{GOAL_CHECKIN_EXTERNAL_REF_PREFIX}{}:round-1", goal.id);
        let err = state
            .store
            .post_message(PostMessage {
                project_slug: "bridge".into(),
                channel: "general".into(),
                author_id: "neon-mac".into(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "squat".into(),
                mentions: Vec::new(),
                source: MessageSource::Mcp,
                external_ref: Some(reserved.clone()),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, BridgeError::InvalidInput(_)));

        // Start live worker for round 1 (unlocked thread -> mentions both) and round 2 (locked -> #general, 0 mentions).
        let ws = state.clone();
        let rx = tx.subscribe();
        let worker = tokio::spawn(async move {
            run_goal_checkin_worker(ws, rx).await;
        });

        let (c1, _) = trigger_goal_checkin_now(&state, &goal.id, "zane")
            .await
            .unwrap();
        let c1 = wait_checkin_done(&state, &goal.id, &c1.id).await;
        let tid = c1.thread_id.clone().unwrap();
        let t_msgs = state
            .store
            .read_messages(bridge_core::ReadMessagesFilter {
                project_slug: Some("bridge".into()),
                channel: Some(thread_channel(&tid)),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(t_msgs.len(), 1);
        assert_eq!(t_msgs[0].external_ref.as_deref(), Some(reserved.as_str()));
        assert_ne!(t_msgs[0].mentions, Vec::<String>::new());

        state
            .store
            .update_thread(
                &tid,
                bridge_core::UpdateThread {
                    locked: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 80 ms\n").unwrap();
        run_git(&repo.0, &["commit", "--quiet", "-am", "80ms"]);
        let (c2, _) = trigger_goal_checkin_now(&state, &goal.id, "zane")
            .await
            .unwrap();
        let c2 = wait_checkin_done(&state, &goal.id, &c2.id).await;
        let gen_msgs = state
            .store
            .read_messages(bridge_core::ReadMessagesFilter {
                project_slug: Some("bridge".into()),
                channel: Some("general".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let fb = gen_msgs
            .iter()
            .find(|m| Some(m.seq) == c2.message_seq)
            .unwrap();
        assert_eq!(fb.mentions, Vec::<String>::new());
        assert!(!fb.body.contains("@opus-mac") && !fb.body.contains("@neon-mac"));

        // Meet target on round 3 -> stop worker BEFORE deciding -> sweep_pending_checkins recovers!
        std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 5 ms\n").unwrap();
        run_git(&repo.0, &["commit", "--quiet", "-am", "5ms"]);
        let (c3, _) = trigger_goal_checkin_now(&state, &goal.id, "zane")
            .await
            .unwrap();
        let c3 = wait_checkin_done(&state, &goal.id, &c3.id).await;
        let card3 = c3.decision_id.clone().unwrap();

        let _ = tx.send(true);
        let _ = worker.await;

        state
            .store
            .decide_approval(bridge_core::DecideApproval {
                approval_id: card3,
                decision: "Mark met".into(),
                selected_options: vec!["Mark met".into()],
                other_text: None,
                allowed_command: None,
                note: None,
                decided_by: "zane".into(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
            })
            .await
            .unwrap();
        assert_eq!(
            state
                .store
                .get_goal(&goal.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            GoalStatus::Paused
        );

        sweep_pending_checkins(&state).await;
        assert_eq!(
            state
                .store
                .get_goal(&goal.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            GoalStatus::Met
        );
    }

    #[tokio::test]
    async fn scheduled_daily_goal_with_zero_checkins_runs_immediately_then_waits_cadence() {
        let repo = make_temp_repo("daily-kickoff", "BRIDGE_METRIC: 100 ms\n");
        let (state, _tx, _worker) = spawn_in_process_state(&repo.0, false).await;
        let goal = state
            .store
            .create_goal(bridge_core::CreateGoal {
                project_slug: "bridge".into(),
                title: "Daily kickoff check".into(),
                statement: "Verify daily goals run Round 1 without waiting 24h.".into(),
                kind: GoalKind::Checklist,
                status: Some(GoalStatus::Active),
                metric_name: None,
                metric_unit: None,
                direction: None,
                verify_suite: None,
                baseline_value: None,
                target_value: None,
                checklist: vec![bridge_core::GoalChecklistItem {
                    id: String::new(),
                    text: "Ship initial milestone".into(),
                    done: false,
                    proof: None,
                }],
                daily_turn_budget: Some(20),
                checkin_cadence: Some(GoalCheckinCadence::Daily),
                stop_after_flat_checkins: Some(3),
                thread_id: None,
                created_by: "operator".into(),
            })
            .await
            .unwrap();

        // First tick runs Round 1 immediately instead of sleeping 24h from `created_at`.
        run_due_goal_checkins(&state).await;
        let after_first = state.store.list_goal_checkins(&goal.id, 10).await.unwrap();
        assert_eq!(after_first.len(), 1);
        assert_eq!(after_first[0].round_number, 1);

        // Immediate second tick respects the 24h daily interval and does not open Round 2.
        run_due_goal_checkins(&state).await;
        let after_second = state.store.list_goal_checkins(&goal.id, 10).await.unwrap();
        assert_eq!(after_second.len(), 1);
    }
}
