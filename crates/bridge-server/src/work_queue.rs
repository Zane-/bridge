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
    DispatchRunState, HandOutTask, HandoutState, ItemFilter, ItemStatus, MemberRole,
    PermissionProfile, ReadMessagesFilter, UsageLimit, WorkQueueAgentOptIn, WorkQueueHandout,
    WorkQueueShift, format_timestamp, parse_timestamp, start_of_utc_day,
};
use bridge_dispatch::{DispatchConfig, EffectiveProjectPolicy, effective_agent_config};
use jiff::{Timestamp, ToSpan};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::health_watchdog::{Failure, classify_failure};
use crate::state::AppState;

const CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Covers the longest turn the dispatcher allows.
const LEASE_SECS: u64 = 7_200;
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

/// Settles finished handouts, then hands out what it can across active project shifts. Returns how
/// many tasks were handed out.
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
    if active_shifts.is_empty() {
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
    Ok(Some(Worker {
        handed: project_handouts
            .iter()
            .filter(|h| h.shift_id == shift.id && h.agent_id.eq_ignore_ascii_case(agent_id))
            .count(),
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

    let handouts = store
        .list_work_queue_handouts(Some(&shift.project_slug), Some(&shift.id))
        .await?;
    let all_open_handouts = store.list_work_queue_handouts(None, None).await?;
    let mut workers =
        available_workers(store, config, shift, &handouts, &all_open_handouts, now).await?;
    if workers.is_empty() {
        return Ok(0);
    }
    let done: BTreeSet<&str> = handouts
        .iter()
        .filter(|h| h.shift_id == shift.id && h.state != HandoutState::Returned)
        .map(|h| h.item_id.as_str())
        .collect();
    // Someone already working in a task's channel, woken there but not yet holding the claim.
    let busy: BTreeSet<String> = store
        .query_dispatch_runs(DispatchRunFilter {
            project_slug: Some(shift.project_slug.clone()),
            active_only: true,
            limit: Some(RECENT_RUNS),
            ..DispatchRunFilter::default()
        })
        .await?
        .into_iter()
        .map(|r| r.scope_key)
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
        // Spread the work: the agent handed the fewest tasks so far goes first.
        let Some(worker) = workers
            .iter_mut()
            .filter(|w| {
                w.free > 0
                    && w.allows_project(&item.project_slug)
                    && policy.allows_agent(&w.agent_id)
            })
            .min_by_key(|w| (w.handed, w.agent_id.clone()))
        else {
            continue;
        };
        if !store
            .goal_scope_allows_agent_edits(&item.project_slug, &scope)
            .await?
            || store
                .goal_budget_spent(&item.project_slug, &scope, waiting.clone())
                .await?
        {
            continue;
        }
        let task = HandOutTask {
            shift_id: shift.id.clone(),
            item_id: item.id.clone(),
            agent_id: worker.agent_id.clone(),
            lease_secs: LEASE_SECS,
        };
        if store.hand_out_task(task).await?.is_some() {
            info!(agent = %worker.agent_id, item = %item.id, "work queue handed out a task");
            worker.free -= 1;
            worker.handed += 1;
            handed += 1;
            waiting.push(scope);
        }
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
