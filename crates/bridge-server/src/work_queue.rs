//! Work queue: while a shift the owner started is on, hands ready tasks to agents.
//!
//! A task goes to an agent as a claim plus a message in its item channel, which the dispatcher
//! runs like any other wakeup, so every dispatch limit still applies. The queue only hands out what
//! an agent can start now: it stays within the agent's concurrency and daily turn cap, and skips
//! agents whose recent turns failed.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bridge_core::{
    BridgeResult, BridgeStore, CloseHandout, DispatchControl, DispatchRun, DispatchRunFilter,
    DispatchRunState, Goal, GoalLinkKind, GoalStatus, HandOutTask, HandoutState, ItemFilter,
    ItemKind, ItemStatus, MemberRole, MessageSource, Milestone, MilestoneStatus, PermissionProfile,
    Priority, ReadMessagesFilter, SYSTEM_AUTHOR_ID, UpdateItem, UsageLimit, WorkItem,
    WorkQueueAgentOptIn, WorkQueueHandout, WorkQueueShift, ac_open_on_merge_children_external_ref,
    format_timestamp, goal_auto_drive_shift_id, has_unchecked_acceptance_criteria,
    is_work_queue_item_blocked, milestone_auto_drive_shift_id, parse_timestamp, start_of_utc_day,
};
use bridge_dispatch::{DispatchConfig, EffectiveProjectPolicy, effective_agent_config};
use jiff::{Timestamp, ToSpan};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::health_watchdog::{Failure, classify_failure};
use crate::milestone_human_check::maybe_raise_milestone_human_check_cards;
use crate::state::AppState;

const CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Covers the longest turn the dispatcher allows.
const LEASE_SECS: u64 = 7_200;
/// Failure-freshness lookback for synthetic milestone auto-drive shifts.
const AUTO_DRIVE_FAILURE_WINDOW_HOURS: i64 = 24;
/// A handout with no turn after this long, on an idle agent, was never picked up.
const NEVER_STARTED_MINUTES: i64 = 30;
/// How long an open handout stays held after a restart retires its turn, giving the dispatcher
/// time to replay the handout message before the queue returns the task.
const RESTART_REPLAY_GRACE_SECS: i64 = 60;
/// How long a rate limited agent is left alone.
const RATE_LIMIT_BACKOFF_HOURS: i64 = 1;
/// Turns in a row that must fail before an agent gets no more tasks this shift.
const FAILURE_STREAK: usize = 3;
/// Runs read per agent.
const RECENT_RUNS: usize = 200;

/// Looks up a project's dispatch config case-insensitively.
pub(crate) fn lookup_project_config<'a>(
    config: &'a DispatchConfig,
    project_slug: &str,
) -> Option<&'a bridge_dispatch::ProjectDispatchConfig> {
    config.projects.get(project_slug).or_else(|| {
        config
            .projects
            .iter()
            .find(|(slug, _)| slug.eq_ignore_ascii_case(project_slug))
            .map(|(_, cfg)| cfg)
    })
}

/// Why the queue cannot hand out tasks on this hub (and optionally for one specific project),
/// whatever the shift says.
///
/// # Errors
/// Returns an error when the store cannot be read.
pub(crate) async fn blocked_reason(
    store: &dyn BridgeStore,
    config: Option<&DispatchConfig>,
    project_slug: Option<&str>,
) -> BridgeResult<Option<&'static str>> {
    let Some(config) = config else {
        return Ok(Some("The hub is not running its own dispatcher."));
    };
    if !config.enabled {
        return Ok(Some("The dispatcher is turned off in dispatch.toml."));
    }
    if let Some(slug) = project_slug {
        let Some(project) = lookup_project_config(config, slug) else {
            return Ok(Some("This project is not configured in the dispatcher."));
        };
        let settings = store.list_project_dispatch_settings().await?;
        let policy = EffectiveProjectPolicy::resolve(project, slug, &settings);
        if !policy.enabled {
            return Ok(Some("Auto-dispatch is disabled for this project."));
        }
        if !policy.allow_agent_worktree_edit || policy.caps_to_read_only() {
            return Ok(Some("Agents cannot edit code in this project."));
        }
    }
    Ok(None)
}

async fn collect_auto_drive_goals_by_project(
    store: &dyn BridgeStore,
    active_shift_projects: &BTreeSet<String>,
) -> BridgeResult<BTreeMap<String, (String, Vec<Goal>)>> {
    let mut by_project: BTreeMap<String, (String, Vec<Goal>)> = BTreeMap::new();
    for goal in store.list_active_goals_for_checkin().await? {
        if goal.status == GoalStatus::Active
            && goal.autonomy.auto_drive
            && goal.autonomy.agent_edits
        {
            let key = goal.project_slug.to_ascii_lowercase();
            if !active_shift_projects.contains(&key) {
                let entry = by_project
                    .entry(key)
                    .or_insert_with(|| (goal.project_slug.clone(), Vec::new()));
                entry.1.push(goal);
            }
        }
    }
    Ok(by_project)
}

/// Settles finished handouts, then hands out what it can across active project shifts, active
/// `auto_drive` milestones, and active `auto_drive` goals (on projects without a full-project
/// human shift). Returns how many tasks were handed out.
///
/// # Errors
/// Returns an error when the store cannot be read or written.
pub async fn run_queue_pass(
    store: &dyn BridgeStore,
    config: Option<&DispatchConfig>,
    now: Timestamp,
) -> BridgeResult<usize> {
    settle(store, now).await?;
    let now_str = format_timestamp(now);
    let active_shifts: Vec<WorkQueueShift> = store
        .list_work_queue_shifts()
        .await?
        .into_iter()
        .filter(|s| s.is_active(&now_str))
        .collect();
    let active_shift_projects: BTreeSet<String> = active_shifts
        .iter()
        .map(|s| s.project_slug.to_ascii_lowercase())
        .collect();

    let mut auto_drive_by_project: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
    let mut all_auto_drive_milestones: BTreeMap<String, (String, Vec<Milestone>)> = BTreeMap::new();
    for milestone in store.list_all_milestones().await? {
        if milestone.status == MilestoneStatus::Active && milestone.auto_drive {
            let key = milestone.project_slug.to_ascii_lowercase();
            if !active_shift_projects.contains(&key) {
                let entry = auto_drive_by_project
                    .entry(key.clone())
                    .or_insert_with(|| (milestone.project_slug.clone(), BTreeSet::new()));
                entry.1.insert(milestone.id.clone());
            }
            let all_entry = all_auto_drive_milestones
                .entry(key)
                .or_insert_with(|| (milestone.project_slug.clone(), Vec::new()));
            all_entry.1.push(milestone);
        }
    }
    let auto_drive_goals_by_project =
        collect_auto_drive_goals_by_project(store, &active_shift_projects).await?;

    if active_shifts.is_empty()
        && auto_drive_by_project.is_empty()
        && auto_drive_goals_by_project.is_empty()
    {
        return Ok(0);
    }
    if blocked_reason(store, config, None).await?.is_some()
        || store.get_dispatch_control().await?.paused
    {
        return Ok(0);
    }
    let Some(config) = config else {
        return Ok(0);
    };
    let mut handed = 0;
    for shift in active_shifts {
        handed += hand_out(store, config, &shift, now).await?;
    }
    for (project_slug, milestones) in auto_drive_by_project.into_values() {
        handed +=
            hand_out_auto_drive_milestones(store, config, &project_slug, &milestones, now).await?;
    }
    for (project_slug, goals) in auto_drive_goals_by_project.into_values() {
        handed += hand_out_auto_drive_goals(store, config, &project_slug, &goals, now).await?;
    }
    if !all_auto_drive_milestones.is_empty() {
        let project_settings = store.list_project_dispatch_settings().await?;
        for (project_slug, milestones) in all_auto_drive_milestones.into_values() {
            let Some(project) = lookup_project_config(config, &project_slug) else {
                continue;
            };
            let policy = EffectiveProjectPolicy::resolve(project, &project_slug, &project_settings);
            if !policy.enabled {
                continue;
            }
            maybe_raise_milestone_human_check_cards(store, &project_slug, &milestones).await?;
        }
    }
    Ok(handed)
}

fn item_scope(item_id: &str) -> String {
    format!("item:{item_id}")
}

fn ended_at(run: &DispatchRun) -> &str {
    run.finished_at.as_deref().unwrap_or(&run.started_at)
}

/// The turn that ran for this handout, if any: still going, or else the last to finish.
fn turn_for<'a>(runs: &'a [DispatchRun], handout: &WorkQueueHandout) -> Option<&'a DispatchRun> {
    let scope = item_scope(&handout.item_id);
    // By message, not by time: a turn for an earlier message can start after the handout. A
    // batch is claimed under its newest message, so a later seq carries this one too.
    let covering = || {
        runs.iter().filter(|r| {
            r.project_slug == handout.project_slug
                && r.scope_key == scope
                && r.trigger_seq >= handout.message_seq
        })
    };
    covering()
        .find(|r| !r.state.is_terminal())
        .or_else(|| covering().max_by_key(|r| ended_at(r)))
}

/// Ends the handouts whose turn is over, or never happened.
async fn settle(store: &dyn BridgeStore, now: Timestamp) -> BridgeResult<()> {
    let handouts = store.list_work_queue_handouts(None, None).await?;
    for handout in handouts.iter().filter(|h| h.state == HandoutState::Open) {
        let runs = store
            .list_dispatch_runs(None, Some(&handout.agent_id), RECENT_RUNS)
            .await?;
        let control = store.get_dispatch_control().await?;
        let outcome = match turn_for(&runs, handout) {
            Some(run)
                if held_by_limit(&runs, run, &control, now)
                    || held_by_restart(run, &control, now) =>
            {
                None
            }
            Some(run) => finished_turn(run),
            None => unstarted(store, handout, &runs, now).await?,
        };
        if let Some((state, note, release)) = outcome {
            store
                .close_work_queue_handout(CloseHandout {
                    id: handout.id.clone(),
                    state,
                    note: note.map(ToString::to_string),
                    release,
                })
                .await?;
        }
    }
    Ok(())
}

/// How a handout ends: its state, a note, and whether to release the claim.
type Ending = (HandoutState, Option<&'static str>, bool);

/// Whether the dispatcher has yet to run a turn again that a usage limit refused. It does so once
/// the limit has reset, it isn't paused and the agent has room, so it is given up on only when none
/// of those has explained the wait for a while.
fn held_by_limit(
    runs: &[DispatchRun],
    run: &DispatchRun,
    control: &DispatchControl,
    now: Timestamp,
) -> bool {
    let Some(limit) = UsageLimit::of_run(run).filter(|_| run.state == DispatchRunState::Retired)
    else {
        return false;
    };
    if control.paused || runs.iter().any(|r| !r.state.is_terminal()) {
        return true;
    }
    let resumed = control.updated_by.as_ref().map(|_| &*control.updated_at);
    let free_since = runs
        .iter()
        .map(ended_at)
        .chain(resumed)
        .filter_map(|at| parse_timestamp(at).ok())
        .fold(limit.resets_at, Timestamp::max);
    free_since
        .checked_add(NEVER_STARTED_MINUTES.minutes())
        .is_ok_and(|end| now <= end)
}

/// Whether a turn cut off by a restart is still inside the short startup window where the
/// dispatcher replays its handout message. Keeping the handout open avoids releasing the claim
/// and handing the task out a second time right before the replay starts.
fn held_by_restart(run: &DispatchRun, control: &DispatchControl, now: Timestamp) -> bool {
    if run.state != DispatchRunState::Retired || UsageLimit::of_run(run).is_some() {
        return false;
    }
    if control.paused {
        return true;
    }
    let Ok(ended) = parse_timestamp(ended_at(run)) else {
        return false;
    };
    let resumed = control
        .updated_by
        .as_ref()
        .and_then(|_| parse_timestamp(&control.updated_at).ok());
    let since = resumed.map_or(ended, |at| ended.max(at));
    since
        .checked_add(RESTART_REPLAY_GRACE_SECS.seconds())
        .is_ok_and(|deadline| now <= deadline)
}

fn finished_turn(run: &DispatchRun) -> Option<Ending> {
    use HandoutState::{Finished, Returned};
    if run.state == DispatchRunState::Retired && UsageLimit::of_run(run).is_some() {
        return Some((Returned, Some("the agent is rate limited"), true));
    }
    Some(match run.state {
        DispatchRunState::Queued | DispatchRunState::Claimed | DispatchRunState::Running => {
            return None;
        }
        DispatchRunState::Succeeded => (Finished, None, false),
        DispatchRunState::Cancelled => (Finished, Some("the turn was cancelled"), true),
        DispatchRunState::TimedOut => (Finished, Some("the turn timed out"), true),
        DispatchRunState::Retired => (Returned, Some("the dispatcher restarted mid-turn"), true),
        DispatchRunState::Failed => match run.error.as_deref().and_then(classify_failure) {
            Some(Failure::SignIn) => (Returned, Some("the agent cannot sign in"), true),
            Some(Failure::RateLimit) => (Returned, Some("the agent is rate limited"), true),
            None => (Finished, Some("the turn failed"), true),
        },
    })
}

/// What to make of a handout no turn has run for.
async fn unstarted(
    store: &dyn BridgeStore,
    handout: &WorkQueueHandout,
    runs: &[DispatchRun],
    now: Timestamp,
) -> BridgeResult<Option<Ending>> {
    let still_held = store.get_item(&handout.item_id).await?.is_some_and(|item| {
        // A mirrored item stays `ready` while claimed.
        (item.status == ItemStatus::InProgress
            || (item.external_readonly && item.status == ItemStatus::Ready))
            && item.pr_number.is_none()
            && item
                .assignee_id
                .is_some_and(|holder| holder.eq_ignore_ascii_case(&handout.agent_id))
    });
    if !still_held {
        return Ok(Some((HandoutState::Finished, None, false)));
    }
    let deadline = format_timestamp(
        now.checked_sub(NEVER_STARTED_MINUTES.minutes())
            .unwrap_or(now),
    );
    // A paused dispatcher or a busy agent can still get to it.
    if handout.created_at > deadline
        || store.get_dispatch_control().await?.paused
        || runs.iter().any(|r| !r.state.is_terminal())
    {
        return Ok(None);
    }
    // An interactive session takes the message without a dispatched turn, and acknowledges it.
    let message = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(handout.project_slug.clone()),
            channel: Some(format!("item:{}", handout.item_id)),
            since: Some(handout.message_seq - 1),
            limit: Some(1),
            ..ReadMessagesFilter::default()
        })
        .await?;
    let taken = message.iter().any(|m| {
        m.seq == handout.message_seq
            && m.reads
                .iter()
                .any(|r| r.reader_id.eq_ignore_ascii_case(&handout.agent_id))
    });
    Ok(Some(if taken {
        (HandoutState::Finished, None, false)
    } else {
        (HandoutState::Returned, Some("the turn never started"), true)
    }))
}

/// Whether the agent's recent turns say it should get no task for now.
fn is_unwell(
    runs: &[DispatchRun],
    control: &DispatchControl,
    shift: &WorkQueueShift,
    now: Timestamp,
) -> bool {
    // Until its usage limit resets, the agent can't start anything it is handed.
    if UsageLimit::standing(runs, control)
        .any(|(_, limit)| limit.stops_every_turn() && limit.resets_at > now)
    {
        return true;
    }
    let mut finished: Vec<&DispatchRun> = runs
        .iter()
        .filter(|r| {
            matches!(
                r.state,
                DispatchRunState::Succeeded | DispatchRunState::Failed | DispatchRunState::TimedOut
            )
        })
        .collect();
    finished.sort_by(|a, b| ended_at(b).cmp(ended_at(a)));
    // Starting a shift says the owner has seen to earlier trouble.
    let this_shift = |run: &DispatchRun| ended_at(run) >= shift.started_at.as_str();
    let backed_off = format_timestamp(
        now.checked_sub(RATE_LIMIT_BACKOFF_HOURS.hours())
            .unwrap_or(now),
    );
    // Every failure since the last success counts: with turns side by side, a sign-in or rate
    // limit failure need not be the newest.
    let mut other_failures = 0;
    for run in finished
        .into_iter()
        .take_while(|r| r.state != DispatchRunState::Succeeded)
    {
        match run.error.as_deref().and_then(classify_failure) {
            Some(Failure::SignIn) if this_shift(run) => return true,
            Some(Failure::RateLimit) if ended_at(run) > backed_off.as_str() => return true,
            None if this_shift(run) => other_failures += 1,
            _ => {}
        }
    }
    other_failures >= FAILURE_STREAK
}

/// An agent with room for more work.
struct Worker {
    agent_id: String,
    /// Tasks it can take now.
    free: u64,
    /// Tasks it has been handed this shift.
    handed: usize,
    /// `Some` for hub-local agents (`dispatch.toml`), `None` for remote member agents.
    config: Option<bridge_dispatch::AgentDispatchConfig>,
    /// Projects a remote member agent's owner can contribute to (`None` for hub-local agents).
    member_projects: Option<BTreeSet<String>>,
}

impl Worker {
    fn allows_project(&self, project_slug: &str) -> bool {
        if let Some(ref cfg) = self.config {
            return cfg.allows_project(project_slug);
        }
        self.member_projects
            .as_ref()
            .is_some_and(|set| set.contains(&project_slug.to_ascii_lowercase()))
    }
}

fn is_opted_in_from_snapshot(
    agent_id: &str,
    owner: Option<&str>,
    opt_ins: &BTreeMap<String, WorkQueueAgentOptIn>,
    has_members: bool,
) -> bool {
    match opt_ins.get(&agent_id.to_ascii_lowercase()) {
        Some(rec) => rec.opted_in && rec.opted_in_member_id.as_deref() == owner,
        None => !has_members,
    }
}

/// The agents that are opted in for `shift.project_slug`, may edit, are well, and are under their
/// limits.
async fn available_workers(
    store: &dyn BridgeStore,
    config: &DispatchConfig,
    shift: &WorkQueueShift,
    shift_ids: &BTreeSet<String>,
    project_handouts: &[WorkQueueHandout],
    all_open_handouts: &[WorkQueueHandout],
    now: Timestamp,
) -> BridgeResult<Vec<Worker>> {
    let overrides = store.list_agent_dispatch_settings().await?;
    let has_members = store.hub_has_members().await?;
    let opt_in_map: BTreeMap<String, WorkQueueAgentOptIn> = store
        .list_work_queue_agent_opt_ins(&shift.project_slug)
        .await?
        .into_iter()
        .map(|rec| (rec.agent_id.to_ascii_lowercase(), rec))
        .collect();
    let tokens = store.list_tokens().await?;
    let mut owner_by_agent: BTreeMap<String, String> = BTreeMap::new();
    for tok in &tokens {
        if let Some(ref member_id) = tok.member_id {
            owner_by_agent
                .entry(tok.agent_id.to_ascii_lowercase())
                .or_insert_with(|| member_id.clone());
        }
    }

    let day_start = start_of_utc_day(now);
    let mut workers = Vec::new();
    let mut seen_agents = BTreeSet::new();

    for base in &config.agents {
        let agent = effective_agent_config(base, &overrides);
        if !agent.enabled || agent.permission_profile != PermissionProfile::WorktreeEdit {
            continue;
        }
        let agent_id = agent.agent_id.trim().to_string();
        let key = agent_id.to_ascii_lowercase();
        seen_agents.insert(key.clone());
        let owner = owner_by_agent.get(&key).map(String::as_str);
        if !is_opted_in_from_snapshot(&agent_id, owner, &opt_in_map, has_members) {
            continue;
        }
        if let Some(worker) = build_worker_slot(
            store,
            &agent_id,
            agent.max_concurrent.max(1),
            agent.daily_turn_cap,
            shift,
            shift_ids,
            project_handouts,
            all_open_handouts,
            &day_start,
            now,
            Some(agent),
            None,
        )
        .await?
        {
            workers.push(worker);
        }
    }

    // Also include opted-in, online remote member agents that belong to this project.
    if has_members {
        append_opted_in_member_workers(
            store,
            &opt_in_map,
            &tokens,
            &seen_agents,
            shift,
            shift_ids,
            project_handouts,
            all_open_handouts,
            &day_start,
            now,
            &mut workers,
        )
        .await?;
    }
    Ok(workers)
}

#[allow(clippy::too_many_arguments)]
async fn build_worker_slot(
    store: &dyn BridgeStore,
    agent_id: &str,
    slots: usize,
    daily_turn_cap: u64,
    shift: &WorkQueueShift,
    shift_ids: &BTreeSet<String>,
    project_handouts: &[WorkQueueHandout],
    all_open_handouts: &[WorkQueueHandout],
    day_start: &str,
    now: Timestamp,
    config: Option<bridge_dispatch::AgentDispatchConfig>,
    member_projects: Option<BTreeSet<String>>,
) -> BridgeResult<Option<Worker>> {
    let runs = store
        .list_dispatch_runs(None, Some(agent_id), RECENT_RUNS)
        .await?;
    let control = store.get_dispatch_control().await?;
    if is_unwell(&runs, &control, shift, now) {
        return Ok(None);
    }
    let waiting = all_open_handouts
        .iter()
        .filter(|h| h.state == HandoutState::Open && h.agent_id.eq_ignore_ascii_case(agent_id))
        .filter(|h| turn_for(&runs, h).is_none_or(|r| r.state.is_terminal()))
        .count();
    let running = runs.iter().filter(|r| !r.state.is_terminal()).count();
    let mut free = slots.saturating_sub(running + waiting) as u64;
    if daily_turn_cap > 0 {
        let used = store.count_daily_dispatch_runs(agent_id, day_start).await?;
        free = free.min(daily_turn_cap.saturating_sub(used + waiting as u64));
    }
    if free == 0 {
        return Ok(None);
    }
    let handed = project_handouts
        .iter()
        .filter(|h| shift_ids.contains(&h.shift_id) && h.agent_id.eq_ignore_ascii_case(agent_id))
        .count();
    Ok(Some(Worker {
        handed,
        agent_id: agent_id.to_string(),
        free,
        config,
        member_projects,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn append_opted_in_member_workers(
    store: &dyn BridgeStore,
    opt_in_map: &BTreeMap<String, WorkQueueAgentOptIn>,
    tokens: &[bridge_core::TokenRecord],
    seen_agents: &BTreeSet<String>,
    shift: &WorkQueueShift,
    shift_ids: &BTreeSet<String>,
    project_handouts: &[WorkQueueHandout],
    all_open_handouts: &[WorkQueueHandout],
    day_start: &str,
    now: Timestamp,
    workers: &mut Vec<Worker>,
) -> BridgeResult<()> {
    let online_agents: BTreeSet<String> = store
        .list_agents()
        .await?
        .into_iter()
        .filter(|a| a.online)
        .map(|a| a.agent_id.to_ascii_lowercase())
        .collect();
    let memberships = store
        .list_project_memberships(None, Some(&shift.project_slug))
        .await?;
    let mut contributor_projects: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for m in memberships {
        if m.role != MemberRole::Viewer {
            contributor_projects
                .entry(m.member_id)
                .or_default()
                .insert(m.project_slug.to_ascii_lowercase());
        }
    }
    let mut added = BTreeSet::new();
    for tok in tokens {
        if tok.revoked_at.is_some() {
            continue;
        }
        let Some(ref member_id) = tok.member_id else {
            continue;
        };
        let key = tok.agent_id.to_ascii_lowercase();
        if seen_agents.contains(&key) || !added.insert(key.clone()) {
            continue;
        }
        if !online_agents.contains(&key)
            || !is_opted_in_from_snapshot(&tok.agent_id, Some(member_id), opt_in_map, true)
        {
            continue;
        }
        let Some(projects) = contributor_projects.get(member_id).cloned() else {
            continue;
        };
        if let Some(worker) = build_worker_slot(
            store,
            &tok.agent_id,
            1,
            0,
            shift,
            shift_ids,
            project_handouts,
            all_open_handouts,
            day_start,
            now,
            None,
            Some(projects),
        )
        .await?
        {
            workers.push(worker);
        }
    }
    Ok(())
}

async fn hand_out(
    store: &dyn BridgeStore,
    config: &DispatchConfig,
    shift: &WorkQueueShift,
    now: Timestamp,
) -> BridgeResult<usize> {
    let Some(project) = lookup_project_config(config, &shift.project_slug) else {
        return Ok(0);
    };
    let project_settings = store.list_project_dispatch_settings().await?;
    let policy = EffectiveProjectPolicy::resolve(project, &shift.project_slug, &project_settings);
    // A turn that cannot edit cannot do a task.
    if !policy.enabled || !policy.allow_agent_worktree_edit || policy.caps_to_read_only() {
        return Ok(0);
    }

    // Someone already working in a task's channel, woken there but not yet holding the claim.
    let busy = active_project_scopes(store, &shift.project_slug).await?;
    let reclaimed = store
        .reclaim_unassigned_in_progress_tasks(&shift.project_slug, None, busy.clone())
        .await?;
    if !reclaimed.is_empty() {
        info!(
            project = %shift.project_slug,
            count = reclaimed.len(),
            "reclaimed unassigned in_progress tasks back to ready"
        );
    }

    let handouts = store
        .list_work_queue_handouts(Some(&shift.project_slug), Some(&shift.id))
        .await?;
    let all_open_handouts = store.list_work_queue_handouts(None, None).await?;
    let shift_ids = BTreeSet::from([shift.id.clone()]);
    let mut workers = available_workers(
        store,
        config,
        shift,
        &shift_ids,
        &handouts,
        &all_open_handouts,
        now,
    )
    .await?;
    if workers.is_empty() {
        return Ok(0);
    }
    let done: BTreeSet<&str> = handouts
        .iter()
        .filter(|h| h.shift_id == shift.id && h.state != HandoutState::Returned)
        .map(|h| h.item_id.as_str())
        .collect();
    // Handed out but not started yet: each will take a turn from its goal's budget.
    let mut waiting: Vec<String> = handouts
        .iter()
        .filter(|h| h.state == HandoutState::Open)
        .map(|h| item_scope(&h.item_id))
        .filter(|scope| !busy.contains(scope))
        .collect();

    let ready = store
        .list_items(ItemFilter {
            project_slug: Some(shift.project_slug.clone()),
            status: Some(ItemStatus::Ready),
            ..ItemFilter::default()
        })
        .await?;
    let mut handed = 0;
    for item in ready {
        if !item.project_slug.eq_ignore_ascii_case(&shift.project_slug) {
            continue;
        }
        let scope = item_scope(&item.id);
        if done.contains(item.id.as_str()) || busy.contains(&scope) {
            continue;
        }
        if try_hand_out_item(
            store,
            &policy,
            &mut workers,
            &mut waiting,
            &item,
            HandoutTarget {
                shift_id: &shift.id,
                allow_milestone_auto_drive: false,
                allow_goal_auto_drive: false,
                crew_allowlist: None,
            },
        )
        .await?
        {
            handed += 1;
        }
    }
    Ok(handed)
}

fn synthetic_auto_drive_shift(project_slug: &str, now: Timestamp) -> WorkQueueShift {
    WorkQueueShift {
        project_slug: project_slug.to_string(),
        id: format!("auto-drive:{project_slug}"),
        stop_at: format_timestamp(
            now.checked_add(AUTO_DRIVE_FAILURE_WINDOW_HOURS.hours())
                .unwrap_or(now),
        ),
        started_at: format_timestamp(
            now.checked_sub(AUTO_DRIVE_FAILURE_WINDOW_HOURS.hours())
                .unwrap_or(now),
        ),
        started_by: SYSTEM_AUTHOR_ID.to_string(),
    }
}

async fn active_project_scopes(
    store: &dyn BridgeStore,
    project_slug: &str,
) -> BridgeResult<BTreeSet<String>> {
    Ok(store
        .query_dispatch_runs(DispatchRunFilter {
            project_slug: Some(project_slug.to_string()),
            active_only: true,
            limit: Some(RECENT_RUNS),
            ..DispatchRunFilter::default()
        })
        .await?
        .into_iter()
        .map(|r| r.scope_key)
        .collect())
}

struct HandoutTarget<'a> {
    shift_id: &'a str,
    allow_milestone_auto_drive: bool,
    allow_goal_auto_drive: bool,
    crew_allowlist: Option<&'a BTreeSet<String>>,
}

/// Spreads work across eligible workers: fewest tasks handed so far first, breaking ties by handle.
fn candidate_worker_indices(
    workers: &[Worker],
    project_slug: &str,
    policy: &EffectiveProjectPolicy,
    crew_allowlist: Option<&BTreeSet<String>>,
) -> Vec<usize> {
    let mut indices: Vec<usize> = workers
        .iter()
        .enumerate()
        .filter(|(_, w)| {
            w.free > 0
                && w.allows_project(project_slug)
                && policy.allows_agent(&w.agent_id)
                && crew_allowlist
                    .is_none_or(|crew| crew.contains(&w.agent_id.trim().to_ascii_lowercase()))
        })
        .map(|(idx, _)| idx)
        .collect();
    indices.sort_by(|&a, &b| {
        (workers[a].handed, workers[a].agent_id.as_str())
            .cmp(&(workers[b].handed, workers[b].agent_id.as_str()))
    });
    indices
}

async fn try_hand_out_item(
    store: &dyn BridgeStore,
    policy: &EffectiveProjectPolicy,
    workers: &mut [Worker],
    waiting: &mut Vec<String>,
    item: &WorkItem,
    target: HandoutTarget<'_>,
) -> BridgeResult<bool> {
    let candidates =
        candidate_worker_indices(workers, &item.project_slug, policy, target.crew_allowlist);
    if candidates.is_empty() {
        return Ok(false);
    }
    let scope = item_scope(&item.id);
    if !store
        .goal_scope_allows_agent_edits(&item.project_slug, &scope)
        .await?
        || store
            .goal_budget_spent(&item.project_slug, &scope, waiting.clone())
            .await?
    {
        return Ok(false);
    }
    for idx in candidates {
        let task = HandOutTask {
            shift_id: target.shift_id.to_string(),
            item_id: item.id.clone(),
            agent_id: workers[idx].agent_id.clone(),
            lease_secs: LEASE_SECS,
            allow_milestone_auto_drive: target.allow_milestone_auto_drive,
            allow_goal_auto_drive: target.allow_goal_auto_drive,
        };
        if store.hand_out_task(task).await?.is_some() {
            info!(
                agent = %workers[idx].agent_id,
                item = %item.id,
                shift = target.shift_id,
                "work queue handed out a task"
            );
            workers[idx].free -= 1;
            workers[idx].handed += 1;
            waiting.push(scope);
            return Ok(true);
        }
    }
    Ok(false)
}

async fn load_milestone_handouts(
    store: &dyn BridgeStore,
    project_slug: &str,
    milestones: &BTreeSet<String>,
) -> BridgeResult<(BTreeSet<String>, Vec<WorkQueueHandout>)> {
    let mut shift_ids = BTreeSet::new();
    let mut handouts = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for milestone_id in milestones {
        let shift_id = milestone_auto_drive_shift_id(milestone_id);
        for handout in store
            .list_work_queue_handouts(Some(project_slug), Some(&shift_id))
            .await?
        {
            if seen_ids.insert(handout.id.clone()) {
                handouts.push(handout);
            }
        }
        shift_ids.insert(shift_id);
    }
    Ok((shift_ids, handouts))
}

/// Hands out ready tasks belonging to active `auto_drive` milestones on `project_slug` when no
/// human `WorkQueueShift` already covers the whole project. Goes through
/// [`BridgeStore::hand_out_task`] so handouts write real `work_queue_handouts` rows settled by
/// [`settle`] and enforce `MAX_RETURNS`, shared-project delegation/origin stamping, and
/// cross-project concurrency and daily caps.
async fn hand_out_auto_drive_milestones(
    store: &dyn BridgeStore,
    config: &DispatchConfig,
    project_slug: &str,
    milestones: &BTreeSet<String>,
    now: Timestamp,
) -> BridgeResult<usize> {
    let Some(project) = lookup_project_config(config, project_slug) else {
        return Ok(0);
    };
    let project_settings = store.list_project_dispatch_settings().await?;
    let policy = EffectiveProjectPolicy::resolve(project, project_slug, &project_settings);
    if !policy.enabled || !policy.allow_agent_worktree_edit || policy.caps_to_read_only() {
        return Ok(0);
    }

    let busy = active_project_scopes(store, project_slug).await?;
    let reclaimed = store
        .reclaim_unassigned_in_progress_tasks(project_slug, Some(milestones.clone()), busy.clone())
        .await?;
    if !reclaimed.is_empty() {
        info!(
            project = project_slug,
            count = reclaimed.len(),
            "reclaimed unassigned in_progress auto-drive tasks back to ready"
        );
    }

    let (milestone_shift_ids, project_handouts) =
        load_milestone_handouts(store, project_slug, milestones).await?;
    let all_open_handouts = store.list_work_queue_handouts(None, None).await?;
    let shift = synthetic_auto_drive_shift(project_slug, now);
    let mut workers = available_workers(
        store,
        config,
        &shift,
        &milestone_shift_ids,
        &project_handouts,
        &all_open_handouts,
        now,
    )
    .await?;
    if workers.is_empty() {
        return Ok(0);
    }

    let mut waiting: Vec<String> = all_open_handouts
        .iter()
        .filter(|h| {
            h.state == HandoutState::Open && h.project_slug.eq_ignore_ascii_case(project_slug)
        })
        .map(|h| item_scope(&h.item_id))
        .filter(|scope| !busy.contains(scope))
        .collect();

    let ready = store
        .list_items(ItemFilter {
            project_slug: Some(project_slug.to_string()),
            status: Some(ItemStatus::Ready),
            ..ItemFilter::default()
        })
        .await?;
    let mut handed = 0;
    for item in ready {
        if !item.project_slug.eq_ignore_ascii_case(project_slug)
            || item.archived_at.is_some()
            || item.pr_number.is_some()
            || !matches!(item.kind, ItemKind::Task | ItemKind::Bug)
        {
            continue;
        }
        let Some(milestone_id) = item
            .milestone_id
            .as_deref()
            .filter(|mid| milestones.contains(*mid))
        else {
            continue;
        };
        let shift_id = milestone_auto_drive_shift_id(milestone_id);
        let scope = item_scope(&item.id);
        if is_work_queue_item_blocked(&shift_id, &item.id, &item.updated_at, &project_handouts)
            || busy.contains(&scope)
        {
            continue;
        }
        if try_hand_out_item(
            store,
            &policy,
            &mut workers,
            &mut waiting,
            &item,
            HandoutTarget {
                shift_id: &shift_id,
                allow_milestone_auto_drive: true,
                allow_goal_auto_drive: false,
                crew_allowlist: None,
            },
        )
        .await?
        {
            handed += 1;
        }
    }
    Ok(handed)
}

const fn priority_rank(priority: Priority) -> u8 {
    match priority {
        Priority::P0 => 0,
        Priority::P1 => 1,
        Priority::P2 => 2,
        Priority::P3 => 3,
    }
}

/// Resolves all item IDs belonging to `goal` in `project_items`: directly linked items, items
/// belonging to linked milestones, and child items (`parent_id`) of either set.
fn resolve_goal_item_ids(goal: &Goal, project_items: &[WorkItem]) -> BTreeSet<String> {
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
    for item in project_items {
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

    let mut all = roots.clone();
    for item in project_items {
        if !item.project_slug.eq_ignore_ascii_case(&goal.project_slug) {
            continue;
        }
        if item
            .parent_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|pid| roots.contains(pid))
        {
            all.insert(item.id.clone());
        }
    }
    all
}

async fn load_goal_handouts(
    store: &dyn BridgeStore,
    project_slug: &str,
    goals: &[Goal],
) -> BridgeResult<(BTreeSet<String>, Vec<WorkQueueHandout>)> {
    let mut shift_ids = BTreeSet::new();
    let mut handouts = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for goal in goals {
        let shift_id = goal_auto_drive_shift_id(&goal.id);
        for handout in store
            .list_work_queue_handouts(Some(project_slug), Some(&shift_id))
            .await?
        {
            if seen_ids.insert(handout.id.clone()) {
                handouts.push(handout);
            }
        }
        shift_ids.insert(shift_id);
    }
    Ok((shift_ids, handouts))
}

async fn item_has_unresolved_blockers(
    store: &dyn BridgeStore,
    item: &WorkItem,
    items_by_id: &BTreeMap<&str, &WorkItem>,
) -> BridgeResult<bool> {
    for raw_id in &item.blocked_by {
        let bid = raw_id.trim();
        if bid.is_empty() {
            continue;
        }
        let status = if let Some(blocker) = items_by_id.get(bid) {
            Some(blocker.status)
        } else {
            store.get_item(bid).await?.map(|b| b.status)
        };
        if status.is_some_and(|st| !matches!(st, ItemStatus::Merged | ItemStatus::Closed)) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn reclaim_unassigned_direct_goal_items(
    store: &dyn BridgeStore,
    project_slug: &str,
    goal_item_ids: &BTreeSet<String>,
    project_items: &mut [WorkItem],
    open_handout_item_ids: &BTreeSet<String>,
    busy: &BTreeSet<String>,
) -> BridgeResult<usize> {
    let parents_with_open_subtasks: BTreeSet<String> = project_items
        .iter()
        .filter(|sub| !matches!(sub.status, ItemStatus::Merged | ItemStatus::Closed))
        .filter_map(|sub| sub.parent_id.as_deref().map(str::trim))
        .filter(|pid| !pid.is_empty())
        .map(ToString::to_string)
        .collect();

    let candidate_indices: Vec<usize> = project_items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            goal_item_ids.contains(&item.id)
                && item.status == ItemStatus::InProgress
                && item
                    .assignee_id
                    .as_deref()
                    .is_none_or(|a| a.trim().is_empty())
                && item.archived_at.is_none()
                && !item.external_readonly
                && item.pr_number.is_none()
                && matches!(item.kind, ItemKind::Task | ItemKind::Bug)
                && !open_handout_item_ids.contains(&item.id)
                && !parents_with_open_subtasks.contains(&item.id)
                && !busy.contains(&item_scope(&item.id))
        })
        .map(|(idx, _)| idx)
        .collect();
    if candidate_indices.is_empty() {
        return Ok(0);
    }

    let open_pr_ref_items = store.list_items_with_open_pr_refs(project_slug).await?;
    let ac_open_pr_refs = store
        .list_items_with_ac_open_on_merge_pr_ref(project_slug)
        .await?;

    let mut reclaimed = 0usize;
    for idx in candidate_indices {
        let item = &project_items[idx];
        if open_pr_ref_items.contains(&item.id) {
            continue;
        }
        if has_unchecked_acceptance_criteria(item)
            && (ac_open_pr_refs.contains(&item.id)
                || store
                    .message_exists_by_external_ref(
                        MessageSource::System,
                        &ac_open_on_merge_children_external_ref(&item.id),
                    )
                    .await?)
        {
            continue;
        }
        let Some(fresh) = store.get_item(&item.id).await? else {
            continue;
        };
        if fresh.status != ItemStatus::InProgress
            || fresh
                .assignee_id
                .as_deref()
                .is_some_and(|a| !a.trim().is_empty())
        {
            continue;
        }
        let updated = store
            .update_item(
                &fresh.id,
                UpdateItem {
                    status: Some(ItemStatus::Ready),
                    ..UpdateItem::default()
                },
            )
            .await?;
        project_items[idx] = updated;
        reclaimed += 1;
    }
    Ok(reclaimed)
}

async fn reclaim_unassigned_goal_items(
    store: &dyn BridgeStore,
    project_slug: &str,
    goals: &[Goal],
    open_handout_item_ids: &BTreeSet<String>,
    busy: &BTreeSet<String>,
) -> BridgeResult<Vec<WorkItem>> {
    let linked_milestone_ids: BTreeSet<String> = goals
        .iter()
        .flat_map(|g| g.links.iter())
        .filter(|l| l.target_kind == GoalLinkKind::Milestone)
        .map(|l| l.target_id.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut reclaimed_count = 0usize;
    if !linked_milestone_ids.is_empty() {
        reclaimed_count += store
            .reclaim_unassigned_in_progress_tasks(
                project_slug,
                Some(linked_milestone_ids),
                busy.clone(),
            )
            .await?
            .len();
    }

    let mut project_items = store
        .list_items(ItemFilter {
            project_slug: Some(project_slug.to_string()),
            ..ItemFilter::default()
        })
        .await?;
    let mut all_goal_item_ids = BTreeSet::new();
    for goal in goals {
        all_goal_item_ids.extend(resolve_goal_item_ids(goal, &project_items));
    }
    reclaimed_count += reclaim_unassigned_direct_goal_items(
        store,
        project_slug,
        &all_goal_item_ids,
        &mut project_items,
        open_handout_item_ids,
        busy,
    )
    .await?;

    if reclaimed_count > 0 {
        info!(
            project = project_slug,
            count = reclaimed_count,
            "reclaimed unassigned in_progress goal auto-drive tasks back to ready"
        );
    }
    Ok(project_items)
}

struct GoalHandoutPassState<'a> {
    policy: &'a EffectiveProjectPolicy,
    workers: &'a mut [Worker],
    waiting: &'a mut Vec<String>,
    open_handout_item_ids: &'a mut BTreeSet<String>,
    busy: &'a BTreeSet<String>,
    project_handouts: &'a [WorkQueueHandout],
    project_items: &'a [WorkItem],
    items_by_id: &'a BTreeMap<&'a str, &'a WorkItem>,
}

async fn hand_out_single_auto_drive_goal(
    store: &dyn BridgeStore,
    goal: &Goal,
    state: &mut GoalHandoutPassState<'_>,
) -> BridgeResult<usize> {
    let goal_item_ids = resolve_goal_item_ids(goal, state.project_items);
    if goal_item_ids.is_empty() {
        return Ok(0);
    }

    let max_concurrent = goal.autonomy.max_concurrent_tasks as usize;
    let mut in_flight_items: BTreeSet<String> = BTreeSet::new();
    for item in state.project_items {
        if !goal_item_ids.contains(&item.id) {
            continue;
        }
        let pr_busy = item
            .pr_number
            .is_some_and(|n| state.busy.contains(&format!("pr:{n}")));
        if state.busy.contains(&item_scope(&item.id))
            || pr_busy
            || state.open_handout_item_ids.contains(&item.id)
        {
            in_flight_items.insert(item.id.clone());
        }
    }
    if in_flight_items.len() >= max_concurrent {
        return Ok(0);
    }

    let crew_allowlist: Option<BTreeSet<String>> = if goal.autonomy.crew.is_empty() {
        None
    } else {
        Some(
            goal.autonomy
                .crew
                .iter()
                .map(|m| m.agent_id.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
        )
    };
    let shift_id = goal_auto_drive_shift_id(&goal.id);

    let mut candidates: Vec<&WorkItem> = state
        .project_items
        .iter()
        .filter(|item| {
            goal_item_ids.contains(&item.id)
                && item.project_slug.eq_ignore_ascii_case(&goal.project_slug)
                && item.status == ItemStatus::Ready
                && item.archived_at.is_none()
                && item.pr_number.is_none()
                && matches!(item.kind, ItemKind::Task | ItemKind::Bug)
                && !state.busy.contains(&item_scope(&item.id))
                && !state.open_handout_item_ids.contains(&item.id)
                && !is_work_queue_item_blocked(
                    &shift_id,
                    &item.id,
                    &item.updated_at,
                    state.project_handouts,
                )
        })
        .collect();
    candidates.sort_by(|a, b| {
        (
            priority_rank(a.priority),
            a.created_at.as_str(),
            a.id.as_str(),
        )
            .cmp(&(
                priority_rank(b.priority),
                b.created_at.as_str(),
                b.id.as_str(),
            ))
    });

    let mut handed = 0usize;
    for item in candidates {
        if in_flight_items.len() >= max_concurrent {
            break;
        }
        if item_has_unresolved_blockers(store, item, state.items_by_id).await? {
            continue;
        }
        if try_hand_out_item(
            store,
            state.policy,
            state.workers,
            state.waiting,
            item,
            HandoutTarget {
                shift_id: &shift_id,
                allow_milestone_auto_drive: false,
                allow_goal_auto_drive: true,
                crew_allowlist: crew_allowlist.as_ref(),
            },
        )
        .await?
        {
            in_flight_items.insert(item.id.clone());
            state.open_handout_item_ids.insert(item.id.clone());
            handed += 1;
        }
    }
    Ok(handed)
}

/// Hands out ready tasks belonging to active `auto_drive` goals (direct links, their children, and
/// items inside linked milestones) on `project_slug` when no human `WorkQueueShift` covers the
/// project. Respects per-goal `max_concurrent_tasks`, `crew` filtering, `daily_turn_budget`, and
/// avoids double-handing out items already claimed by `auto_drive` milestones.
async fn hand_out_auto_drive_goals(
    store: &dyn BridgeStore,
    config: &DispatchConfig,
    project_slug: &str,
    goals: &[Goal],
    now: Timestamp,
) -> BridgeResult<usize> {
    let Some(project) = lookup_project_config(config, project_slug) else {
        return Ok(0);
    };
    let project_settings = store.list_project_dispatch_settings().await?;
    let policy = EffectiveProjectPolicy::resolve(project, project_slug, &project_settings);
    if !policy.enabled || !policy.allow_agent_worktree_edit || policy.caps_to_read_only() {
        return Ok(0);
    }

    let busy = active_project_scopes(store, project_slug).await?;
    let all_open_handouts = store.list_work_queue_handouts(None, None).await?;
    let mut open_handout_item_ids: BTreeSet<String> = all_open_handouts
        .iter()
        .filter(|h| {
            h.state == HandoutState::Open && h.project_slug.eq_ignore_ascii_case(project_slug)
        })
        .map(|h| h.item_id.clone())
        .collect();

    let project_items =
        reclaim_unassigned_goal_items(store, project_slug, goals, &open_handout_item_ids, &busy)
            .await?;

    let (goal_shift_ids, project_handouts) = load_goal_handouts(store, project_slug, goals).await?;
    let shift = synthetic_auto_drive_shift(project_slug, now);
    let mut workers = available_workers(
        store,
        config,
        &shift,
        &goal_shift_ids,
        &project_handouts,
        &all_open_handouts,
        now,
    )
    .await?;
    if workers.is_empty() {
        return Ok(0);
    }

    let mut waiting: Vec<String> = all_open_handouts
        .iter()
        .filter(|h| {
            h.state == HandoutState::Open && h.project_slug.eq_ignore_ascii_case(project_slug)
        })
        .map(|h| item_scope(&h.item_id))
        .filter(|scope| !busy.contains(scope))
        .collect();
    let items_by_id: BTreeMap<&str, &WorkItem> = project_items
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect();

    let mut pass_state = GoalHandoutPassState {
        policy: &policy,
        workers: &mut workers,
        waiting: &mut waiting,
        open_handout_item_ids: &mut open_handout_item_ids,
        busy: &busy,
        project_handouts: &project_handouts,
        project_items: &project_items,
        items_by_id: &items_by_id,
    };

    let mut handed = 0usize;
    for goal in goals {
        handed += hand_out_single_auto_drive_goal(store, goal, &mut pass_state).await?;
    }
    Ok(handed)
}

/// Runs a pass every half minute, and when woken, until `shutdown_rx` signals `true`.
pub async fn run_work_queue(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    let mut tick = tokio::time::interval(CHECK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            _ = tick.tick() => {}
            () = state.work_queue_wake.notified() => {}
        }
        let config = state
            .dispatch_baseline
            .reloader()
            .map(|r| r.current_config());
        if let Err(err) =
            run_queue_pass(state.store.as_ref(), config.as_ref(), Timestamp::now()).await
        {
            warn!(error = %err, "work queue pass failed; will retry");
        }
    }
}
