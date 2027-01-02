//! Stall watchdog: detects stuck open work items, routes branch-owning PR wakeups, and
//! posts exponential-backoff, daily-budgeted nudges without LLM cost.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use bridge_core::{
    AUTOPILOT_EXTERNAL_REF_PREFIX, AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, AgentPresence, AgentRole,
    ApprovalFilter, ApprovalState, BridgeResult, BridgeStore, ChecksStatusClass,
    DEFAULT_DAILY_STALL_WAKEUP_CAP, DispatchRouteFilter, DispatchRun, DispatchRunFilter,
    DispatchRunState, Goal, GoalLinkKind, GoalStatus, ItemFilter, ItemKind, ItemStatus,
    MAX_MESSAGE_LIMIT, Message, MessageSource, MilestoneStatus, PermissionProfile, PostMessage,
    ProjectDispatchSettings, ReadMessagesFilter, ReviewRecord, ReviewVerdict, SYSTEM_AUTHOR_ID,
    SessionRoute, StallKind, StalledItem, UsageLimit, WorkItem, ac_open_on_merge_pr_external_ref,
    classify_checks_status, extract_pr_numbers, format_timestamp, is_expired, is_full_commit_sha,
    model_family, parse_timestamp, utc_date_key,
};
use jiff::{Timestamp, ToSpan};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::autopilot_checks::resolve_pending_opposite_reviewer;
use crate::autopilot_health::{is_valid_mention_handle, resolve_item_author_handle};
use crate::autopilots::sanitize_untrusted_snippet;

/// Watchdog polling interval.
const CHECK_INTERVAL: Duration = Duration::from_secs(180);
/// Silence threshold for claimed `in_progress` items with an active (unexpired) lease.
const QUIET_IN_PROGRESS_MINUTES: i64 = 45;
/// Shorter grace window for claimed `in_progress` items whose latest run was retired on worker
/// recovery (not a usage-limit hold) and was never picked back up.
const RETIRED_IN_PROGRESS_MINUTES: i64 = 5;
/// Grace window for cross-model approved, green-CI PRs before flagging as stalled.
const APPROVED_UNMERGED_MINUTES: i64 = 15;
/// Grace window for PRs with requested changes or merge conflicts before flagging as stalled.
const UNADDRESSED_REVIEW_OR_CONFLICT_MINUTES: i64 = 30;
/// Grace window for green-CI unreviewed PRs before flagging as awaiting review.
const AWAITING_REVIEW_MINUTES: i64 = 30;
/// Rolling lookback window for per-`(item_id, kind)` stall wakeup backoff and caps.
const STALL_WAKEUP_WINDOW_HOURS: i64 = 24;
/// Maximum automatic stall wakeups posted for one `(item_id, kind)` in any 24h window.
pub const MAX_STALL_WAKEUPS_PER_ITEM_KIND_PER_24H: usize = 4;
/// Default maximum automatic stall wakeups posted per UTC day for general project nudges
/// (and separately for each active `auto_drive` milestone) when no project override is set.
pub const MAX_DAILY_STALL_WAKEUPS_PER_PROJECT: usize = DEFAULT_DAILY_STALL_WAKEUP_CAP as usize;
/// Maximum message history pages scanned per project for backoff/budget accounting.
const MAX_HISTORY_PAGES: usize = 20;
/// Recent dispatch runs queried per project during stall detection.
const RECENT_PROJECT_RUNS: usize = 200;
/// Hub-authored metadata line prefix embedding the observation timestamp of a stall wakeup.
const OBSERVED_LINE_PREFIX: &str = "Stall watchdog · Observed: ";
/// Suffix on the metadata line recording which daily budget bucket paid for this wakeup.
const BUDGET_TAG_PREFIX: &str = " · Budget: ";
const BUDGET_GENERAL_TAG: &str = "general";
const BUDGET_MILESTONE_PREFIX: &str = "milestone:";

/// Resolves the best `item:<owner_id>` channel for `item` by matching `item.branch` against open
/// `session_routes` in the same project, ranking by:
/// 1. `route.agent_id` matching `preferred_agent` (case-insensitive),
/// 2. `owner_id == item.parent_id`,
/// 3. most recent `route.updated_at`.
///
/// Falls back to `format!("item:{}", item.id)` when `item.branch` is empty or no open matching
/// branch-owning route exists.
pub async fn resolve_branch_owning_item_channel(
    store: &dyn BridgeStore,
    item: &WorkItem,
    preferred_agent: Option<&str>,
) -> String {
    let fallback = format!("item:{}", item.id);
    if item.is_fork {
        return fallback;
    }
    let Some(branch) = item
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    else {
        return fallback;
    };

    let Ok(routes) = store
        .list_session_routes(DispatchRouteFilter {
            project_slug: Some(item.project_slug.clone()),
            ..DispatchRouteFilter::default()
        })
        .await
    else {
        return fallback;
    };

    let mut owner_cache: BTreeMap<String, Option<WorkItem>> = BTreeMap::new();
    let mut best: Option<((bool, bool, String), String)> = None;

    for route in routes {
        if route.worktree_branch.as_deref().map(str::trim) != Some(branch) {
            continue;
        }
        let Some(owner_id) = route
            .scope_key
            .strip_prefix("item:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        if !owner_cache.contains_key(owner_id) {
            let fetched = store.get_item(owner_id).await.ok().flatten();
            owner_cache.insert(owner_id.to_string(), fetched);
        }
        let Some(Some(owner_item)) = owner_cache.get(owner_id) else {
            continue;
        };
        if !is_open_same_project_owner(owner_item, &item.project_slug) {
            continue;
        }

        let rank = branch_owner_rank(&route, item, owner_id, preferred_agent);
        if best.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
            best = Some((rank, owner_item.id.clone()));
        }
    }

    best.map_or(fallback, |(_, owner_id)| format!("item:{owner_id}"))
}

fn is_open_same_project_owner(owner_item: &WorkItem, project_slug: &str) -> bool {
    owner_item.project_slug.eq_ignore_ascii_case(project_slug)
        && !matches!(owner_item.status, ItemStatus::Merged | ItemStatus::Closed)
        && owner_item.archived_at.is_none()
}

fn branch_owner_rank(
    route: &SessionRoute,
    item: &WorkItem,
    owner_id: &str,
    preferred_agent: Option<&str>,
) -> (bool, bool, String) {
    let matches_agent = preferred_agent
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .is_some_and(|pref| route.agent_id.trim().eq_ignore_ascii_case(pref));
    let is_parent = item.parent_id.as_deref().map(str::trim) == Some(owner_id);
    (matches_agent, is_parent, route.updated_at.clone())
}

/// Pure in-memory equivalent of [`resolve_branch_owning_item_channel`] using preloaded routes and
/// items to avoid N+1 store reads during stall scans.
fn resolve_branch_owning_channel_from_snapshot(
    routes: &[SessionRoute],
    items_by_id: &BTreeMap<String, &WorkItem>,
    item: &WorkItem,
    preferred_agent: Option<&str>,
) -> String {
    let fallback = format!("item:{}", item.id);
    if item.is_fork {
        return fallback;
    }
    let Some(branch) = item
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    else {
        return fallback;
    };

    let mut best: Option<((bool, bool, String), String)> = None;
    for route in routes {
        if route.worktree_branch.as_deref().map(str::trim) != Some(branch) {
            continue;
        }
        let Some(owner_id) = route
            .scope_key
            .strip_prefix("item:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(owner_item) = items_by_id.get(owner_id) else {
            continue;
        };
        if !is_open_same_project_owner(owner_item, &item.project_slug) {
            continue;
        }
        let rank = branch_owner_rank(route, item, owner_id, preferred_agent);
        if best.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
            best = Some((rank, owner_item.id.clone()));
        }
    }

    best.map_or(fallback, |(_, owner_id)| format!("item:{owner_id}"))
}

#[derive(Clone, Copy)]
struct LatestScopeRun {
    ended_at: Timestamp,
    retired_without_limit: bool,
}

#[derive(Default)]
struct ProjectScanContext {
    active_scopes: BTreeSet<String>,
    latest_run_ended_by_scope: BTreeMap<String, Timestamp>,
    latest_run_by_scope_agent: BTreeMap<(String, String), LatestScopeRun>,
    routes: Vec<SessionRoute>,
    merged_pr_numbers: BTreeSet<u64>,
    open_pr_numbers: BTreeSet<u64>,
    items_with_open_child_pr: BTreeSet<String>,
}

#[derive(Clone, Copy, Default)]
struct ItemRunSnapshot {
    has_active_run: bool,
    latest_run_ended: Option<Timestamp>,
    assignee_latest_run: Option<LatestScopeRun>,
    has_open_child_pr: bool,
}

fn item_run_snapshot(
    ctx: &ProjectScanContext,
    items_by_id: &BTreeMap<String, &WorkItem>,
    agents: &[AgentPresence],
    item: &WorkItem,
) -> ItemRunSnapshot {
    let preferred_agent = item
        .assignee_id
        .as_deref()
        .and_then(non_empty_trimmed)
        .map(ToString::to_string)
        .or_else(|| resolve_item_author_handle(agents, item));
    let branch_scope = resolve_branch_owning_channel_from_snapshot(
        &ctx.routes,
        items_by_id,
        item,
        preferred_agent.as_deref(),
    );
    let scopes = item_activity_scopes(item, &branch_scope);
    ItemRunSnapshot {
        has_active_run: scopes.iter().any(|s| ctx.active_scopes.contains(s)),
        latest_run_ended: scopes
            .iter()
            .filter_map(|s| ctx.latest_run_ended_by_scope.get(s).copied())
            .max(),
        assignee_latest_run: latest_assignee_scope_run(ctx, &scopes, item.assignee_id.as_deref()),
        has_open_child_pr: ctx.items_with_open_child_pr.contains(&item.id),
    }
}

/// Detects all currently stalled open work items across `project_slug` (or every project when
/// `None`) as of `now`.
///
/// # Errors
/// Returns an error when the store cannot be read.
pub async fn detect_stalled_items(
    store: &dyn BridgeStore,
    project_slug: Option<&str>,
    now: Timestamp,
) -> BridgeResult<Vec<StalledItem>> {
    let scoped_slug = project_slug
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let items = store
        .list_items(ItemFilter {
            project_slug: scoped_slug.clone(),
            ..ItemFilter::default()
        })
        .await?;
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let items_by_id: BTreeMap<String, &WorkItem> =
        items.iter().map(|it| (it.id.clone(), it)).collect();
    let open_items: Vec<&WorkItem> = items
        .iter()
        .filter(|it| {
            !matches!(it.status, ItemStatus::Merged | ItemStatus::Closed)
                && it.archived_at.is_none()
        })
        .collect();
    if open_items.is_empty() {
        return Ok(Vec::new());
    }

    let projects = load_project_scan_contexts(store, &items, &open_items).await?;
    let agents = store.list_agents().await?;
    let owner_agents = store.list_owner_agents().await?;
    let mut reviews_by_item: BTreeMap<String, Vec<ReviewRecord>> = BTreeMap::new();
    for review in store.list_all_reviews().await? {
        reviews_by_item
            .entry(review.item_id.clone())
            .or_default()
            .push(review);
    }

    let mut stalled = Vec::new();
    for item in open_items {
        let proj_key = item.project_slug.to_ascii_lowercase();
        let Some(ctx) = projects.get(&proj_key) else {
            continue;
        };
        let run_snap = item_run_snapshot(ctx, &items_by_id, &agents, item);
        if !run_snap.has_active_run {
            if let Some(entry) = check_in_progress_stall(
                store,
                item,
                run_snap.latest_run_ended,
                run_snap.assignee_latest_run,
                run_snap.has_open_child_pr,
                now,
            )
            .await?
            {
                stalled.push(entry);
            }
            let item_reviews = reviews_by_item.get(&item.id).map_or(&[][..], Vec::as_slice);
            check_pr_stalls(
                store,
                &agents,
                &owner_agents,
                item,
                item_reviews,
                run_snap.latest_run_ended,
                now,
                &mut stalled,
            )
            .await?;
            if let Some(entry) = check_stale_blocker_stall(
                store,
                &agents,
                item,
                &items_by_id,
                scoped_slug.is_some(),
                &ctx.merged_pr_numbers,
                &ctx.open_pr_numbers,
            )
            .await?
            {
                stalled.push(entry);
            }
        }
    }

    sort_stalled_items(&mut stalled);
    Ok(stalled)
}

fn latest_assignee_scope_run(
    ctx: &ProjectScanContext,
    scopes: &[String],
    assignee_id: Option<&str>,
) -> Option<LatestScopeRun> {
    let agent_key = assignee_id
        .and_then(non_empty_trimmed)?
        .to_ascii_lowercase();
    scopes
        .iter()
        .filter_map(|s| {
            ctx.latest_run_by_scope_agent
                .get(&(s.clone(), agent_key.clone()))
                .copied()
        })
        .max_by(|a, b| {
            a.ended_at
                .cmp(&b.ended_at)
                .then_with(|| b.retired_without_limit.cmp(&a.retired_without_limit))
        })
}

async fn load_project_scan_contexts(
    store: &dyn BridgeStore,
    all_items: &[WorkItem],
    open_items: &[&WorkItem],
) -> BridgeResult<BTreeMap<String, ProjectScanContext>> {
    let mut projects: BTreeMap<String, ProjectScanContext> = BTreeMap::new();
    for item in all_items {
        let proj_key = item.project_slug.to_ascii_lowercase();
        let entry = projects.entry(proj_key).or_default();
        if let Some(pr_num) = item.pr_number.filter(|&n| n > 0) {
            if item.status == ItemStatus::Merged {
                entry.merged_pr_numbers.insert(pr_num);
            } else if item.status != ItemStatus::Closed && item.archived_at.is_none() {
                entry.open_pr_numbers.insert(pr_num);
            }
        }
        if item.kind == ItemKind::Pr
            && !matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
            && item.archived_at.is_none()
            && let Some(parent_id) = item.parent_id.as_deref().and_then(non_empty_trimmed)
        {
            entry.items_with_open_child_pr.insert(parent_id.to_string());
        }
    }

    let mut loaded_projects = BTreeSet::new();
    for item in open_items {
        let proj_key = item.project_slug.to_ascii_lowercase();
        if !loaded_projects.insert(proj_key.clone()) {
            continue;
        }
        let ctx = projects.entry(proj_key).or_default();
        let active_runs = store
            .query_dispatch_runs(DispatchRunFilter {
                project_slug: Some(item.project_slug.clone()),
                active_only: true,
                limit: Some(RECENT_PROJECT_RUNS),
                ..DispatchRunFilter::default()
            })
            .await?;
        for run in &active_runs {
            if !run.state.is_terminal() {
                ctx.active_scopes.insert(run.scope_key.clone());
            }
        }
        let recent_runs = store
            .query_dispatch_runs(DispatchRunFilter {
                project_slug: Some(item.project_slug.clone()),
                active_only: false,
                limit: Some(RECENT_PROJECT_RUNS),
                ..DispatchRunFilter::default()
            })
            .await?;
        for run in &recent_runs {
            if !run.state.is_terminal() {
                ctx.active_scopes.insert(run.scope_key.clone());
            }
            if let Ok(ts) = parse_timestamp(run_ended_at(run)) {
                ctx.latest_run_ended_by_scope
                    .entry(run.scope_key.clone())
                    .and_modify(|existing| *existing = (*existing).max(ts))
                    .or_insert(ts);
                let agent_key = run.agent_id.trim().to_ascii_lowercase();
                if !agent_key.is_empty() {
                    let candidate = LatestScopeRun {
                        ended_at: ts,
                        retired_without_limit: run.state == DispatchRunState::Retired
                            && run.cancel_requested_at.is_none()
                            && UsageLimit::of_run(run).is_none(),
                    };
                    ctx.latest_run_by_scope_agent
                        .entry((run.scope_key.clone(), agent_key))
                        .and_modify(|existing| {
                            if candidate.ended_at > existing.ended_at
                                || (candidate.ended_at == existing.ended_at
                                    && !candidate.retired_without_limit)
                            {
                                *existing = candidate;
                            }
                        })
                        .or_insert(candidate);
                }
            }
        }
        ctx.routes = store
            .list_session_routes(DispatchRouteFilter {
                project_slug: Some(item.project_slug.clone()),
                ..DispatchRouteFilter::default()
            })
            .await?;
    }
    Ok(projects)
}

async fn has_pending_item_approval(
    store: &dyn BridgeStore,
    item: &WorkItem,
    now: Timestamp,
) -> BridgeResult<bool> {
    let pending = store
        .list_approvals(ApprovalFilter {
            project_slug: Some(item.project_slug.clone()),
            channel: Some(format!("item:{}", item.id)),
            state: Some(ApprovalState::Pending),
            limit: Some(10),
        })
        .await?;
    Ok(pending.iter().any(|a| {
        a.expires_at
            .as_deref()
            .and_then(non_empty_trimmed)
            .is_none_or(|exp| !is_expired(exp, now).unwrap_or(false))
    }))
}

fn build_quiet_in_progress_stall(
    item: &WorkItem,
    assignee: &str,
    latest: Timestamp,
    retired_recovery: bool,
) -> StalledItem {
    let (summary, recommended_action) = if retired_recovery {
        (
            format!(
                "In progress by {assignee}; last run was retired on worker recovery with no active run for over {RETIRED_IN_PROGRESS_MINUTES}m"
            ),
            format!(
                "Resume work on item {}, open a PR, or release it back to ready",
                item.id
            ),
        )
    } else {
        (
            format!(
                "In progress by {assignee} with no activity or active run for over {QUIET_IN_PROGRESS_MINUTES}m"
            ),
            format!(
                "Post a progress update, open a PR, or release item {}",
                item.id
            ),
        )
    };
    StalledItem {
        item_id: item.id.clone(),
        project_slug: item.project_slug.clone(),
        milestone_id: item.milestone_id.clone(),
        title: item.title.clone(),
        kind: StallKind::QuietInProgress,
        summary,
        owner_id: Some(assignee.to_string()),
        pr_number: item.pr_number,
        stale_since: format_timestamp(latest),
        recommended_action,
    }
}

async fn check_in_progress_stall(
    store: &dyn BridgeStore,
    item: &WorkItem,
    latest_run_ended: Option<Timestamp>,
    assignee_latest_run: Option<LatestScopeRun>,
    has_open_child_pr: bool,
    now: Timestamp,
) -> BridgeResult<Option<StalledItem>> {
    if item.status != ItemStatus::InProgress {
        return Ok(None);
    }
    let Some(assignee) = item.assignee_id.as_deref().and_then(non_empty_trimmed) else {
        return Ok(None);
    };
    if let Some(exp) = item.lease_expires_at.as_deref().and_then(non_empty_trimmed)
        && is_expired(exp, now).unwrap_or(false)
    {
        return Ok(Some(StalledItem {
            item_id: item.id.clone(),
            project_slug: item.project_slug.clone(),
            milestone_id: item.milestone_id.clone(),
            title: item.title.clone(),
            kind: StallKind::ExpiredLease,
            summary: format!("Claim lease for {assignee} expired with no active run"),
            owner_id: Some(assignee.to_string()),
            pr_number: item.pr_number,
            stale_since: exp.to_string(),
            recommended_action: format!(
                "Renew lease on item {} or release it back to ready",
                item.id
            ),
        }));
    }
    let Some(mut latest) = latest_activity(item, latest_run_ended, None) else {
        return Ok(None);
    };
    let retired_recovery = item.pr_number.is_none()
        && !has_open_child_pr
        && assignee_latest_run.is_some_and(|r| r.retired_without_limit);
    let threshold = if retired_recovery {
        RETIRED_IN_PROGRESS_MINUTES
    } else {
        QUIET_IN_PROGRESS_MINUTES
    };
    if older_than_minutes(latest, now, threshold) {
        let recent_msgs = store
            .read_messages(ReadMessagesFilter {
                project_slug: Some(item.project_slug.clone()),
                channel: Some(format!("item:{}", item.id)),
                limit: Some(10),
                ..ReadMessagesFilter::default()
            })
            .await?;
        if let Some(msg_ts) = recent_msgs
            .iter()
            .filter(|m| m.source != MessageSource::System)
            .filter_map(|m| parse_timestamp(&m.created_at).ok())
            .max()
        {
            latest = latest.max(msg_ts);
        }
        if retired_recovery
            && older_than_minutes(latest, now, RETIRED_IN_PROGRESS_MINUTES)
            && !has_pending_item_approval(store, item, now).await?
        {
            return Ok(Some(build_quiet_in_progress_stall(
                item, assignee, latest, true,
            )));
        }
        if older_than_minutes(latest, now, QUIET_IN_PROGRESS_MINUTES) {
            return Ok(Some(build_quiet_in_progress_stall(
                item, assignee, latest, false,
            )));
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn check_pr_stalls(
    store: &dyn BridgeStore,
    agents: &[AgentPresence],
    owner_agents: &[AgentPresence],
    item: &WorkItem,
    item_reviews: &[ReviewRecord],
    latest_run_ended: Option<Timestamp>,
    now: Timestamp,
    out: &mut Vec<StalledItem>,
) -> BridgeResult<()> {
    if item.external_readonly
        || item.is_draft
        || item.is_fork
        || item.pr_state.is_some_and(bridge_core::PrState::is_terminal)
    {
        return Ok(());
    }
    let Some(pr_number) = item.pr_number.filter(|&n| n > 0) else {
        return Ok(());
    };
    // A task kept open after its PR merged (because acceptance criteria remain unchecked) must
    // not emit PR lifecycle stalls for that already-merged PR. A newer `pr_number` attached to
    // the same task later has a distinct ref and is still watched normally.
    if store
        .message_exists_by_external_ref(
            MessageSource::System,
            &ac_open_on_merge_pr_external_ref(&item.id, pr_number),
        )
        .await?
    {
        return Ok(());
    }
    let owner_id = resolve_item_author_handle(agents, item)
        .or_else(|| non_empty_trimmed(&item.author_id).map(ToString::to_string));

    if !matches!(
        item.status,
        ItemStatus::Blocked | ItemStatus::ChangesRequested
    ) && classify_checks_status(item.checks_status.as_deref()) == ChecksStatusClass::Green
        && item.has_conflicts != Some(true)
        && let Some(sha) = item
            .head_sha
            .as_deref()
            .map(str::trim)
            .filter(|s| is_full_commit_sha(s))
    {
        if let Some(approval) =
            find_qualifying_approval(store, agents, item, sha, item_reviews).await?
        {
            let approval_ts = parse_timestamp(&approval.created_at).ok();
            if let Some(latest) = latest_activity(item, latest_run_ended, approval_ts)
                && older_than_minutes(latest, now, APPROVED_UNMERGED_MINUTES)
            {
                out.push(StalledItem {
                    item_id: item.id.clone(),
                    project_slug: item.project_slug.clone(),
                    milestone_id: item.milestone_id.clone(),
                    title: item.title.clone(),
                    kind: StallKind::ApprovedUnmerged,
                    summary: format!(
                        "PR #{pr_number} is cross-model approved with green checks but remains unmerged"
                    ),
                    owner_id: owner_id.clone(),
                    pr_number: Some(pr_number),
                    stale_since: format_timestamp(latest),
                    recommended_action: format!(
                        "Merge PR #{pr_number} via bridge_pr_merge or open a merge_pr approval card"
                    ),
                });
            }
        } else {
            maybe_push_awaiting_review_stall(
                agents,
                owner_agents,
                item,
                pr_number,
                sha,
                item_reviews,
                latest_run_ended,
                now,
                out,
            );
        }
    }

    let changes_requested = item.status == ItemStatus::ChangesRequested;
    let has_conflicts = item.has_conflicts == Some(true);
    if changes_requested || has_conflicts {
        let latest_creq_ts = item_reviews
            .iter()
            .filter(|r| r.verdict == ReviewVerdict::ChangesRequested)
            .filter_map(|r| parse_timestamp(&r.created_at).ok())
            .max();
        if let Some(latest) = latest_activity(item, latest_run_ended, latest_creq_ts)
            && older_than_minutes(latest, now, UNADDRESSED_REVIEW_OR_CONFLICT_MINUTES)
        {
            let summary = match (changes_requested, has_conflicts) {
                (true, true) => {
                    format!("PR #{pr_number} has unaddressed review changes and merge conflicts")
                }
                (true, false) => {
                    format!("PR #{pr_number} has unaddressed requested review changes")
                }
                (false, true) => {
                    format!("PR #{pr_number} has unresolved base-branch merge conflicts")
                }
                (false, false) => unreachable!(),
            };
            out.push(StalledItem {
                item_id: item.id.clone(),
                project_slug: item.project_slug.clone(),
                milestone_id: item.milestone_id.clone(),
                title: item.title.clone(),
                kind: StallKind::UnaddressedReviewOrConflict,
                summary,
                owner_id,
                pr_number: Some(pr_number),
                stale_since: format_timestamp(latest),
                recommended_action: format!(
                    "Address review feedback or resolve conflicts on PR #{pr_number} and push a new commit"
                ),
            });
        }
    }

    Ok(())
}

async fn check_stale_blocker_stall(
    store: &dyn BridgeStore,
    agents: &[AgentPresence],
    item: &WorkItem,
    items_by_id: &BTreeMap<String, &WorkItem>,
    project_scoped: bool,
    merged_pr_numbers: &BTreeSet<u64>,
    open_pr_numbers: &BTreeSet<u64>,
) -> BridgeResult<Option<StalledItem>> {
    if item.status != ItemStatus::Blocked || item.external_readonly {
        return Ok(None);
    }
    let Some(summary) = detect_stale_blocker_reason(
        store,
        item,
        items_by_id,
        project_scoped,
        merged_pr_numbers,
        open_pr_numbers,
    )
    .await?
    else {
        return Ok(None);
    };
    let owner_id = item
        .assignee_id
        .as_deref()
        .and_then(non_empty_trimmed)
        .map(ToString::to_string)
        .or_else(|| resolve_item_author_handle(agents, item));
    Ok(Some(StalledItem {
        item_id: item.id.clone(),
        project_slug: item.project_slug.clone(),
        milestone_id: item.milestone_id.clone(),
        title: item.title.clone(),
        kind: StallKind::StaleBlockerRef,
        summary,
        owner_id,
        pr_number: item.pr_number,
        stale_since: item.updated_at.clone(),
        recommended_action: format!(
            "Verify blockers on item {} and unblock or move it to ready",
            item.id
        ),
    }))
}

/// Deterministic severity-first ordering matching the UI stall panel.
pub(crate) fn sort_stalled_items(items: &mut [StalledItem]) {
    items.sort_by(|a, b| {
        stall_severity_rank(a.kind)
            .cmp(&stall_severity_rank(b.kind))
            .then_with(|| a.stale_since.cmp(&b.stale_since))
            .then_with(|| a.project_slug.cmp(&b.project_slug))
            .then_with(|| a.item_id.cmp(&b.item_id))
    });
}

const fn stall_severity_rank(kind: StallKind) -> u8 {
    match kind {
        StallKind::ExpiredLease => 0,
        StallKind::UnaddressedReviewOrConflict => 1,
        StallKind::ApprovedUnmerged => 2,
        StallKind::AwaitingReview => 3,
        StallKind::StaleBlockerRef => 4,
        StallKind::QuietInProgress => 5,
    }
}

fn item_activity_scopes(item: &WorkItem, branch_scope: &str) -> Vec<String> {
    let mut scopes = vec![format!("item:{}", item.id)];
    if branch_scope != scopes[0] {
        scopes.push(branch_scope.to_string());
    }
    if let Some(pr_num) = item.pr_number.filter(|&n| n > 0) {
        scopes.push(format!("pr:{pr_num}"));
    }
    scopes
}

fn run_ended_at(run: &DispatchRun) -> &str {
    run.finished_at.as_deref().unwrap_or(&run.started_at)
}

fn non_empty_trimmed(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn latest_activity(
    item: &WorkItem,
    latest_run_ended: Option<Timestamp>,
    extra: Option<Timestamp>,
) -> Option<Timestamp> {
    let mut best = parse_timestamp(&item.updated_at).ok()?;
    if let Some(ts) = latest_run_ended {
        best = best.max(ts);
    }
    if let Some(ts) = extra {
        best = best.max(ts);
    }
    Some(best)
}

fn older_than_minutes(since: Timestamp, now: Timestamp, minutes: i64) -> bool {
    since
        .checked_add(minutes.minutes())
        .is_ok_and(|threshold| now >= threshold)
}

fn normalized_model_family(raw: Option<&str>) -> Option<String> {
    let trimmed = raw
        .map(str::trim)
        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("unknown"))?;
    model_family(Some(trimmed))
}

async fn find_qualifying_approval(
    store: &dyn BridgeStore,
    agents: &[AgentPresence],
    item: &WorkItem,
    sha: &str,
    reviews: &[ReviewRecord],
) -> BridgeResult<Option<ReviewRecord>> {
    let resolved_author = resolve_item_author_handle(agents, item);
    let author_family = normalized_model_family(item.author_model.as_deref()).or_else(|| {
        let lookup = resolved_author.as_deref().unwrap_or(item.author_id.trim());
        agents
            .iter()
            .find(|a| a.agent_id.trim().eq_ignore_ascii_case(lookup))
            .and_then(|a| normalized_model_family(Some(&a.model)))
    });
    let Some(author_family) = author_family else {
        return Ok(None);
    };

    let head_reviews: Vec<&ReviewRecord> = reviews
        .iter()
        .filter(|r| r.head_sha.trim().eq_ignore_ascii_case(sha))
        .collect();
    if head_reviews
        .iter()
        .any(|r| r.verdict == ReviewVerdict::ChangesRequested)
    {
        return Ok(None);
    }

    let disqualified = store.disqualified_approvers(&item.id, sha).await?;
    let mut latest: BTreeMap<String, &ReviewRecord> = BTreeMap::new();
    for review in head_reviews.into_iter().filter(|r| !r.from_github_sync) {
        let key = review.reviewer_id.trim().to_ascii_lowercase();
        latest
            .entry(key)
            .and_modify(|existing| {
                if review.created_at >= existing.created_at {
                    *existing = review;
                }
            })
            .or_insert(review);
    }

    let approval = latest
        .values()
        .filter(|r| {
            r.verdict == ReviewVerdict::Approved
                && !r
                    .reviewer_id
                    .trim()
                    .eq_ignore_ascii_case(item.author_id.trim())
                && resolved_author
                    .as_deref()
                    .is_none_or(|a| !r.reviewer_id.trim().eq_ignore_ascii_case(a.trim()))
                && !disqualified
                    .iter()
                    .any(|h| h.trim().eq_ignore_ascii_case(r.reviewer_id.trim()))
                && normalized_model_family(r.reviewer_model.as_deref())
                    .is_some_and(|family| family != author_family)
        })
        .max_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        })
        .map(|r| (*r).clone());

    Ok(approval)
}

async fn detect_stale_blocker_reason(
    store: &dyn BridgeStore,
    item: &WorkItem,
    items_by_id: &BTreeMap<String, &WorkItem>,
    project_scoped: bool,
    merged_pr_numbers: &BTreeSet<u64>,
    open_pr_numbers: &BTreeSet<u64>,
) -> BridgeResult<Option<String>> {
    let blocker_ids: Vec<&str> = item
        .blocked_by
        .iter()
        .filter_map(|id| non_empty_trimmed(id))
        .collect();
    if !blocker_ids.is_empty() {
        let mut all_resolved = true;
        for bid in &blocker_ids {
            let status = if let Some(blocker) = items_by_id.get(*bid) {
                Some(blocker.status)
            } else if project_scoped {
                store.get_item(bid).await?.map(|b| b.status)
            } else {
                None
            };
            if let Some(st) = status
                && !matches!(st, ItemStatus::Merged | ItemStatus::Closed)
            {
                all_resolved = false;
                break;
            }
        }
        if all_resolved {
            return Ok(Some(
                "All blocked_by references are already resolved or missing".to_string(),
            ));
        }
        return Ok(None);
    }

    let mut mentioned_prs = extract_pr_numbers(&item.title);
    mentioned_prs.extend(extract_pr_numbers(&item.description));
    if mentioned_prs.iter().any(|n| open_pr_numbers.contains(n)) {
        return Ok(None);
    }
    if let Some(merged_pr) = mentioned_prs
        .into_iter()
        .find(|n| merged_pr_numbers.contains(n))
    {
        return Ok(Some(format!(
            "Blocked item references PR #{merged_pr}, which is already merged"
        )));
    }

    Ok(None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StallBudgetBucket {
    General,
    AutoDriveMilestone(String),
}

#[derive(Debug, Clone)]
struct StallWakeupRecord {
    item_id: String,
    kind: StallKind,
    day: String,
    attempt: usize,
    observed_at: Timestamp,
    budget: Option<StallBudgetBucket>,
}

#[derive(Default)]
struct ProjectWakeupHistory {
    /// Today's stall wakeups outside active `auto_drive` milestones.
    daily_general_count: usize,
    /// Today's stall wakeups counted separately per active `auto_drive` milestone.
    daily_auto_drive_by_milestone: BTreeMap<String, usize>,
    /// Attempts within the last 24h for `(item_id, kind)`, ordered by `observed_at` ascending.
    recent_by_item_kind: BTreeMap<(String, StallKind), Vec<Timestamp>>,
    /// Highest attempt number already used on `today_ymd` for `(item_id, kind)`.
    max_attempt_today: BTreeMap<(String, StallKind), usize>,
}

fn parse_stall_wakeup_message(msg: &Message) -> Option<StallWakeupRecord> {
    if msg.source != MessageSource::System
        || !msg.author_id.trim().eq_ignore_ascii_case(SYSTEM_AUTHOR_ID)
    {
        return None;
    }
    let ext = msg.external_ref.as_deref()?.trim();
    let rest = ext
        .strip_prefix(AUTOPILOT_WORK_EXTERNAL_REF_PREFIX)
        .or_else(|| ext.strip_prefix(AUTOPILOT_EXTERNAL_REF_PREFIX))?
        .strip_prefix("stall:")?;

    let mut parts = rest.rsplitn(4, ':');
    let attempt = parts.next()?.parse::<usize>().ok()?;
    let day = parts.next()?.to_string();
    let kind = StallKind::from_str(parts.next()?).ok()?;
    let item_id = parts.next()?.to_string();
    if item_id.is_empty() || day.is_empty() {
        return None;
    }
    let (observed_at, budget) = match parse_observed_line(&msg.body) {
        Some((ts, budget)) => (ts, budget),
        None => (parse_timestamp(&msg.created_at).ok()?, None),
    };

    Some(StallWakeupRecord {
        item_id,
        kind,
        day,
        attempt,
        observed_at,
        budget,
    })
}

fn parse_observed_line(body: &str) -> Option<(Timestamp, Option<StallBudgetBucket>)> {
    let rest = body
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(OBSERVED_LINE_PREFIX))?;
    let (ts_raw, budget_raw) = match rest.split_once(BUDGET_TAG_PREFIX) {
        Some((ts, b)) => (ts.trim(), Some(b.trim())),
        None => (rest.trim(), None),
    };
    let ts = parse_timestamp(ts_raw).ok()?;
    let budget = budget_raw.and_then(|tag| {
        if tag == BUDGET_GENERAL_TAG {
            Some(StallBudgetBucket::General)
        } else {
            tag.strip_prefix(BUDGET_MILESTONE_PREFIX)
                .map(str::trim)
                .filter(|mid| !mid.is_empty())
                .map(|mid| StallBudgetBucket::AutoDriveMilestone(mid.to_string()))
        }
    });
    Some((ts, budget))
}

fn parse_observed_timestamp(body: &str) -> Option<Timestamp> {
    parse_observed_line(body).map(|(ts, _)| ts)
}

#[allow(clippy::too_many_arguments)]
fn maybe_push_awaiting_review_stall(
    agents: &[AgentPresence],
    owner_agents: &[AgentPresence],
    item: &WorkItem,
    pr_number: u64,
    sha: &str,
    item_reviews: &[ReviewRecord],
    latest_run_ended: Option<Timestamp>,
    now: Timestamp,
    out: &mut Vec<StalledItem>,
) {
    let head_reviews: Vec<&ReviewRecord> = item_reviews
        .iter()
        .filter(|r| r.head_sha.trim().eq_ignore_ascii_case(sha))
        .collect();
    let Some(reviewer) =
        resolve_pending_opposite_reviewer(agents, owner_agents, item, &head_reviews)
    else {
        return;
    };
    if let Some(latest) = latest_activity(item, latest_run_ended, None)
        && older_than_minutes(latest, now, AWAITING_REVIEW_MINUTES)
    {
        out.push(StalledItem {
            item_id: item.id.clone(),
            project_slug: item.project_slug.clone(),
            milestone_id: item.milestone_id.clone(),
            title: item.title.clone(),
            kind: StallKind::AwaitingReview,
            summary: format!(
                "PR #{pr_number} has green checks and has been waiting for cross-model review for over {AWAITING_REVIEW_MINUTES}m"
            ),
            owner_id: Some(reviewer),
            pr_number: Some(pr_number),
            stale_since: format_timestamp(latest),
            recommended_action: format!(
                "Review PR #{pr_number} and submit your verdict via bridge_review_submit"
            ),
        });
    }
}

async fn load_project_wakeup_history(
    store: &dyn BridgeStore,
    project_slug: &str,
    item_auto_drive_milestone: &BTreeMap<String, String>,
    now: Timestamp,
    today_ymd: &str,
) -> BridgeResult<ProjectWakeupHistory> {
    let window_start = now
        .checked_sub(STALL_WAKEUP_WINDOW_HOURS.hours())
        .unwrap_or(now);
    let window_start_str = format_timestamp(window_start);

    let mut history = ProjectWakeupHistory::default();
    let mut before: Option<i64> = None;

    for _ in 0..MAX_HISTORY_PAGES {
        let batch = store
            .read_messages(ReadMessagesFilter {
                project_slug: Some(project_slug.to_string()),
                before,
                limit: Some(MAX_MESSAGE_LIMIT),
                ..ReadMessagesFilter::default()
            })
            .await?;
        if batch.is_empty() {
            break;
        }
        for msg in &batch {
            let Some(rec) = parse_stall_wakeup_message(msg) else {
                continue;
            };
            let key = (rec.item_id.clone(), rec.kind);
            if rec.day == today_ymd {
                let bucket = rec.budget.unwrap_or_else(|| {
                    item_auto_drive_milestone.get(&rec.item_id).cloned().map_or(
                        StallBudgetBucket::General,
                        StallBudgetBucket::AutoDriveMilestone,
                    )
                });
                match bucket {
                    StallBudgetBucket::AutoDriveMilestone(mid) => {
                        *history
                            .daily_auto_drive_by_milestone
                            .entry(mid)
                            .or_insert(0) += 1;
                    }
                    StallBudgetBucket::General => {
                        history.daily_general_count += 1;
                    }
                }
                history
                    .max_attempt_today
                    .entry(key.clone())
                    .and_modify(|max| *max = (*max).max(rec.attempt))
                    .or_insert(rec.attempt);
            }
            if rec.observed_at >= window_start && rec.observed_at <= now {
                history
                    .recent_by_item_kind
                    .entry(key)
                    .or_default()
                    .push(rec.observed_at);
            }
        }
        let oldest = batch.first();
        if batch.len() < MAX_MESSAGE_LIMIT
            || oldest.is_some_and(|m| {
                m.created_at < window_start_str
                    && parse_observed_timestamp(&m.body).is_none_or(|ts| ts < window_start)
            })
        {
            break;
        }
        before = oldest.map(|m| m.seq);
    }

    for timestamps in history.recent_by_item_kind.values_mut() {
        timestamps.sort();
    }

    Ok(history)
}

/// Resolves the effective daily stall wakeup cap for a project (`None` means unlimited).
fn effective_daily_stall_cap(proj_settings: Option<&ProjectDispatchSettings>) -> Option<usize> {
    match proj_settings.and_then(|s| s.daily_stall_wakeup_cap) {
        Some(0) => None,
        Some(cap) => Some(cap as usize),
        None => Some(MAX_DAILY_STALL_WAKEUPS_PER_PROJECT),
    }
}

const fn required_backoff_minutes(prior_attempts_in_24h: usize) -> Option<i64> {
    match prior_attempts_in_24h {
        0 => Some(0),
        1 => Some(15),
        2 => Some(30),
        3 => Some(60),
        _ => None,
    }
}

fn defang_inline(raw: &str, max_chars: usize) -> String {
    let single_line: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let defanged = single_line.replace('@', "@\u{200B}");
    if defanged.chars().count() > max_chars {
        let mut s: String = defanged.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        defanged
    }
}

struct WakeupPassContext<'a> {
    agents: &'a [AgentPresence],
    now: Timestamp,
    now_str: &'a str,
    today_ymd: &'a str,
}

struct BuiltStallMessage {
    external_ref: String,
    channel: String,
    author_role: Option<AgentRole>,
    body: String,
    mentions: Vec<String>,
}

async fn build_stall_wakeup_message(
    store: &dyn BridgeStore,
    ctx: &WakeupPassContext<'_>,
    proj_settings: Option<&ProjectDispatchSettings>,
    auto_drive_milestone_id: Option<&str>,
    item: &WorkItem,
    stalled: &StalledItem,
    attempt: usize,
) -> BuiltStallMessage {
    let valid_owner = stalled
        .owner_id
        .as_deref()
        .map(str::trim)
        .filter(|h| is_valid_mention_handle(h))
        .map(ToString::to_string)
        .or_else(|| {
            // Never fall back to the PR author when requesting an opposite-model review.
            if stalled.kind == StallKind::AwaitingReview {
                None
            } else {
                resolve_item_author_handle(ctx.agents, item)
            }
        });

    let channel = if item.is_fork || stalled.kind == StallKind::AwaitingReview {
        format!("item:{}", item.id)
    } else {
        resolve_branch_owning_item_channel(store, item, valid_owner.as_deref()).await
    };

    let allows_worktree_edit = proj_settings.is_none_or(|s| {
        s.allow_agent_worktree_edit != Some(false)
            && s.max_permission_profile != Some(PermissionProfile::ReadReviewReply)
    });
    let actionable_kind = matches!(
        stalled.kind,
        StallKind::ExpiredLease
            | StallKind::QuietInProgress
            | StallKind::ApprovedUnmerged
            | StallKind::UnaddressedReviewOrConflict
            | StallKind::AwaitingReview
    );
    let use_work_prefix =
        !item.is_fork && actionable_kind && valid_owner.is_some() && allows_worktree_edit;

    // Reuse existing hub-reserved prefixes (`autopilot-work:` for actionable worktree-edit
    // wakeups; `autopilot:` for read-only/unassigned or StaleBlockerRef notices). Both are
    // rejected for non-hub callers in the store and keep read-only notices strictly non-edit.
    let prefix = if use_work_prefix {
        AUTOPILOT_WORK_EXTERNAL_REF_PREFIX
    } else {
        AUTOPILOT_EXTERNAL_REF_PREFIX
    };
    let external_ref = format!(
        "{prefix}stall:{}:{}:{}:{attempt}",
        item.id,
        stalled.kind.as_str(),
        ctx.today_ymd,
    );

    let (mention_prefix, mentions, author_role) = match valid_owner {
        Some(ref owner) => (
            format!("@{owner} "),
            vec![owner.clone()],
            Some(AgentRole::Agent),
        ),
        None => (String::new(), Vec::new(), Some(AgentRole::ReadOnly)),
    };
    let safe_title = sanitize_untrusted_snippet(&item.title, 140);
    let safe_summary = defang_inline(&stalled.summary, 240);
    let safe_action = defang_inline(&stalled.recommended_action, 240);
    let pr_label = stalled
        .pr_number
        .map_or_else(String::new, |n| format!(" (PR #{n})"));
    let budget_tag = match auto_drive_milestone_id {
        Some(mid) => format!("{BUDGET_MILESTONE_PREFIX}{mid}"),
        None => BUDGET_GENERAL_TAG.to_string(),
    };
    let body = format!(
        "{mention_prefix}[Stall: {}] {safe_title}{pr_label}\n\
         {safe_summary}\n\
         Item: {} · Next: {safe_action}\n\
         {OBSERVED_LINE_PREFIX}{}{BUDGET_TAG_PREFIX}{budget_tag}",
        stalled.kind.as_str(),
        item.id,
        ctx.now_str,
    );

    BuiltStallMessage {
        external_ref,
        channel,
        author_role,
        body,
        mentions,
    }
}

async fn maybe_post_stall_wakeup(
    store: &dyn BridgeStore,
    ctx: &WakeupPassContext<'_>,
    proj_settings: Option<&ProjectDispatchSettings>,
    auto_drive_milestone_id: Option<&str>,
    history: &mut ProjectWakeupHistory,
    stalled: &StalledItem,
) -> BridgeResult<bool> {
    if let Some(cap) = effective_daily_stall_cap(proj_settings) {
        let used = match auto_drive_milestone_id {
            Some(mid) => history
                .daily_auto_drive_by_milestone
                .get(mid)
                .copied()
                .unwrap_or(0),
            None => history.daily_general_count,
        };
        if used >= cap {
            return Ok(false);
        }
    }

    let item_kind_key = (stalled.item_id.clone(), stalled.kind);
    let prior_timestamps = history
        .recent_by_item_kind
        .get(&item_kind_key)
        .map_or(&[][..], Vec::as_slice);
    if prior_timestamps.len() >= MAX_STALL_WAKEUPS_PER_ITEM_KIND_PER_24H {
        return Ok(false);
    }
    let Some(wait_mins) = required_backoff_minutes(prior_timestamps.len()) else {
        return Ok(false);
    };
    if let Some(&last_ts) = prior_timestamps.last()
        && !older_than_minutes(last_ts, ctx.now, wait_mins)
    {
        return Ok(false);
    }

    let Some(item) = store.get_item(&stalled.item_id).await? else {
        return Ok(false);
    };
    if item.is_fork || item.needs_human {
        return Ok(false);
    }
    let attempt = history
        .max_attempt_today
        .get(&item_kind_key)
        .copied()
        .unwrap_or(0)
        + 1;
    let built = build_stall_wakeup_message(
        store,
        ctx,
        proj_settings,
        auto_drive_milestone_id,
        &item,
        stalled,
        attempt,
    )
    .await;
    if store
        .message_exists_by_external_ref(MessageSource::System, &built.external_ref)
        .await?
    {
        return Ok(false);
    }

    store
        .post_message(PostMessage {
            project_slug: item.project_slug.clone(),
            channel: built.channel,
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: built.author_role,
            body: built.body,
            mentions: built.mentions,
            source: MessageSource::System,
            external_ref: Some(built.external_ref),
        })
        .await?;

    info!(
        item = %item.id,
        project = %item.project_slug,
        kind = stalled.kind.as_str(),
        attempt,
        "posted stall watchdog wakeup"
    );
    if let Some(mid) = auto_drive_milestone_id {
        *history
            .daily_auto_drive_by_milestone
            .entry(mid.to_string())
            .or_insert(0) += 1;
    } else {
        history.daily_general_count += 1;
    }
    history
        .max_attempt_today
        .insert(item_kind_key.clone(), attempt);
    history
        .recent_by_item_kind
        .entry(item_kind_key)
        .or_default()
        .push(ctx.now);
    Ok(true)
}

/// Resolves all item IDs belonging to any active `auto_drive` goal (direct item links, items
/// belonging to linked milestones, and child items of either).
fn resolve_auto_drive_goal_items(goals: &[Goal], all_items: &[WorkItem]) -> BTreeSet<String> {
    let mut covered = BTreeSet::new();
    for goal in goals {
        let direct_ids: BTreeSet<&str> = goal
            .links
            .iter()
            .filter(|l| l.target_kind == GoalLinkKind::Item)
            .map(|l| l.target_id.trim())
            .filter(|s| !s.is_empty())
            .collect();
        let milestone_ids: BTreeSet<&str> = goal
            .links
            .iter()
            .filter(|l| l.target_kind == GoalLinkKind::Milestone)
            .map(|l| l.target_id.trim())
            .filter(|s| !s.is_empty())
            .collect();

        let mut roots: BTreeSet<String> = direct_ids.iter().map(|s| (*s).to_string()).collect();
        for item in all_items {
            if !item.project_slug.eq_ignore_ascii_case(&goal.project_slug) {
                continue;
            }
            if direct_ids.contains(item.id.as_str())
                || item
                    .milestone_id
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|mid| milestone_ids.contains(mid))
            {
                roots.insert(item.id.clone());
            }
        }
        covered.extend(roots.iter().cloned());
        for item in all_items {
            if !item.project_slug.eq_ignore_ascii_case(&goal.project_slug) {
                continue;
            }
            if item
                .parent_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|pid| roots.contains(pid))
            {
                covered.insert(item.id.clone());
            }
        }
    }
    covered
}

async fn goal_budget_allows_stall_wakeup(
    store: &dyn BridgeStore,
    stalled: &StalledItem,
) -> BridgeResult<bool> {
    let item_scope = format!("item:{}", stalled.item_id);
    if store
        .goal_budget_spent(&stalled.project_slug, &item_scope, Vec::new())
        .await?
    {
        return Ok(false);
    }
    if let Some(pr_num) = stalled.pr_number
        && store
            .goal_budget_spent(&stalled.project_slug, &format!("pr:{pr_num}"), Vec::new())
            .await?
    {
        return Ok(false);
    }
    Ok(true)
}

struct AutoDriveStallContext {
    active_shift_projects: BTreeSet<String>,
    auto_drive_milestones: BTreeSet<String>,
    item_auto_drive_milestone: BTreeMap<String, String>,
    auto_drive_goal_items: BTreeSet<String>,
}

async fn load_auto_drive_stall_context(
    store: &dyn BridgeStore,
    now_str: &str,
) -> BridgeResult<AutoDriveStallContext> {
    let active_shift_projects: BTreeSet<String> = store
        .list_work_queue_shifts()
        .await?
        .into_iter()
        .filter(|s| s.is_active(now_str))
        .map(|s| s.project_slug.to_ascii_lowercase())
        .collect();

    let auto_drive_milestones: BTreeSet<String> = store
        .list_all_milestones()
        .await?
        .into_iter()
        .filter(|m| m.status == MilestoneStatus::Active && m.auto_drive)
        .map(|m| m.id)
        .collect();

    let auto_drive_goals: Vec<Goal> = store
        .list_active_goals_for_checkin()
        .await?
        .into_iter()
        .filter(|g| {
            g.status == GoalStatus::Active && g.autonomy.auto_drive && g.autonomy.agent_edits
        })
        .collect();

    let all_items = if auto_drive_milestones.is_empty() && auto_drive_goals.is_empty() {
        Vec::new()
    } else {
        store.list_items(ItemFilter::default()).await?
    };
    let item_auto_drive_milestone: BTreeMap<String, String> = if auto_drive_milestones.is_empty() {
        BTreeMap::new()
    } else {
        all_items
            .iter()
            .filter_map(|it| {
                let mid = it.milestone_id.as_ref()?;
                auto_drive_milestones
                    .contains(mid)
                    .then_some((it.id.clone(), mid.clone()))
            })
            .collect()
    };
    let auto_drive_goal_items = resolve_auto_drive_goal_items(&auto_drive_goals, &all_items);

    Ok(AutoDriveStallContext {
        active_shift_projects,
        auto_drive_milestones,
        item_auto_drive_milestone,
        auto_drive_goal_items,
    })
}

/// Runs one stall-watchdog pass across all enabled projects as of `now`, posting backoff-gated,
/// daily-budgeted nudges and returning how many stall wakeups were posted.
///
/// # Errors
/// Returns an error when the store cannot be read or written.
pub async fn run_stall_watchdog_pass(
    store: &dyn BridgeStore,
    now: Timestamp,
) -> BridgeResult<usize> {
    if store.get_dispatch_control().await?.paused {
        return Ok(0);
    }

    let settings_by_project: BTreeMap<String, ProjectDispatchSettings> = store
        .list_project_dispatch_settings()
        .await?
        .into_iter()
        .map(|s| (s.project_slug.to_ascii_lowercase(), s))
        .collect();

    let stalled_items = detect_stalled_items(store, None, now).await?;
    if stalled_items.is_empty() {
        return Ok(0);
    }

    let now_str = format_timestamp(now);
    let drive_ctx = load_auto_drive_stall_context(store, &now_str).await?;
    let agents = store.list_agents().await?;
    let today_ymd = utc_date_key(now);
    let pass_ctx = WakeupPassContext {
        agents: &agents,
        now,
        now_str: &now_str,
        today_ymd: &today_ymd,
    };
    let mut history_by_project: BTreeMap<String, ProjectWakeupHistory> = BTreeMap::new();
    let mut posted = 0usize;

    for stalled in &stalled_items {
        let proj_key = stalled.project_slug.to_ascii_lowercase();
        let proj_settings = settings_by_project.get(&proj_key);
        if proj_settings.is_some_and(|s| s.enabled == Some(false)) {
            continue;
        }

        let auto_drive_mid = stalled
            .milestone_id
            .as_deref()
            .filter(|mid| drive_ctx.auto_drive_milestones.contains(*mid));
        let in_auto_drive_goal = drive_ctx.auto_drive_goal_items.contains(&stalled.item_id);

        // ExpiredLease and QuietInProgress wakeups only fire automatically when the project has
        // an active WorkQueueShift OR the item belongs to an Active auto_drive milestone or goal.
        if matches!(
            stalled.kind,
            StallKind::ExpiredLease | StallKind::QuietInProgress
        ) && !drive_ctx.active_shift_projects.contains(&proj_key)
            && auto_drive_mid.is_none()
            && !in_auto_drive_goal
        {
            continue;
        }

        if !goal_budget_allows_stall_wakeup(store, stalled).await? {
            continue;
        }

        if !history_by_project.contains_key(&proj_key) {
            let loaded = load_project_wakeup_history(
                store,
                &stalled.project_slug,
                &drive_ctx.item_auto_drive_milestone,
                now,
                &today_ymd,
            )
            .await?;
            history_by_project.insert(proj_key.clone(), loaded);
        }
        let Some(history) = history_by_project.get_mut(&proj_key) else {
            continue;
        };

        if maybe_post_stall_wakeup(
            store,
            &pass_ctx,
            proj_settings,
            auto_drive_mid,
            history,
            stalled,
        )
        .await?
        {
            posted += 1;
        }
    }

    Ok(posted)
}

/// Runs [`run_stall_watchdog_pass`] every 180 seconds until `shutdown_rx` signals `true`.
pub async fn run_stall_watchdog(
    store: Arc<dyn BridgeStore>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut tick = tokio::time::interval(CHECK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tick.tick() => {
                let now = Timestamp::now();
                if let Err(err) = run_stall_watchdog_pass(store.as_ref(), now).await {
                    warn!(error = %err, "stall watchdog pass failed; will retry");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bridge_core::{ItemKind, Priority, UpsertProject};
    use bridge_store::SqliteStore;

    use super::*;

    fn sample_in_progress_item(id: &str, updated_at: Timestamp, lease_exp: Timestamp) -> WorkItem {
        WorkItem {
            id: id.to_string(),
            project_slug: "alpha".to_string(),
            external_id: None,
            title: "Active WIP task".to_string(),
            kind: ItemKind::Task,
            status: ItemStatus::InProgress,
            priority: Priority::P1,
            description: String::new(),
            author_id: "ada".to_string(),
            author_model: Some("claude-sonnet-4".to_string()),
            assignee_id: Some("ada".to_string()),
            claimed_at: Some(format_timestamp(updated_at)),
            lease_expires_at: Some(format_timestamp(lease_exp)),
            lease_note: None,
            claim_scope: None,
            pr_number: None,
            pr_url: None,
            pr_state: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            has_conflicts: None,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            archived_at: None,
            created_at: format_timestamp(updated_at),
            updated_at: format_timestamp(updated_at),
        }
    }

    #[tokio::test]
    async fn quiet_in_progress_respects_recent_non_system_messages_and_ignores_system_messages() {
        let store = SqliteStore::open_in_memory().unwrap();
        store
            .upsert_project(UpsertProject {
                slug: "alpha".to_string(),
                name: "Alpha".to_string(),
                repo: None,
                default_branch: Some("main".to_string()),
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .unwrap();

        let msg_time = Timestamp::now();
        let old_updated = msg_time.checked_sub(90.minutes()).unwrap();
        let lease_exp = msg_time.checked_add(120.minutes()).unwrap();
        let item = sample_in_progress_item("item-quiet-chat", old_updated, lease_exp);

        // 1. No messages in item:<id> -> flagged QuietInProgress when item.updated_at is 90m old.
        let check_at = msg_time.checked_add(5.minutes()).unwrap();
        let flagged = check_in_progress_stall(&store, &item, None, None, false, check_at)
            .await
            .unwrap();
        assert!(matches!(
            flagged.as_ref().map(|s| s.kind),
            Some(StallKind::QuietInProgress)
        ));

        // 2. A recent System message alone must NOT suppress QuietInProgress.
        store
            .post_message(PostMessage {
                project_slug: "alpha".to_string(),
                channel: format!("item:{}", item.id),
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_display: Some("Bridge".to_string()),
                author_role: Some(AgentRole::Agent),
                body: "automated system nudge".to_string(),
                mentions: Vec::new(),
                source: MessageSource::System,
                external_ref: None,
            })
            .await
            .unwrap();
        let still_flagged = check_in_progress_stall(&store, &item, None, None, false, check_at)
            .await
            .unwrap();
        assert!(matches!(
            still_flagged.as_ref().map(|s| s.kind),
            Some(StallKind::QuietInProgress)
        ));

        // 3. A recent non-system message in item:<id> suppresses QuietInProgress.
        let update_msg = store
            .post_message(PostMessage {
                project_slug: "alpha".to_string(),
                channel: format!("item:{}", item.id),
                author_id: "ada".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "Still running tests, almost ready for PR".to_string(),
                mentions: Vec::new(),
                source: MessageSource::Mcp,
                external_ref: None,
            })
            .await
            .unwrap();
        let suppressed = check_in_progress_stall(&store, &item, None, None, false, check_at)
            .await
            .unwrap();
        assert!(
            suppressed.is_none(),
            "recent non-system progress message must suppress QuietInProgress: {suppressed:?}"
        );

        // 4. Once 45m elapses after that non-system message, QuietInProgress fires again with
        //    stale_since anchored to the message timestamp.
        let later = parse_timestamp(&update_msg.created_at)
            .unwrap()
            .checked_add(46.minutes())
            .unwrap();
        let reflagged = check_in_progress_stall(&store, &item, None, None, false, later)
            .await
            .unwrap();
        assert_eq!(
            reflagged.as_ref().map(|s| s.kind),
            Some(StallKind::QuietInProgress)
        );
        assert_eq!(
            reflagged.as_ref().map(|s| s.stale_since.as_str()),
            Some(update_msg.created_at.as_str())
        );
    }
}
