//! Work queue: while a shift the owner started is on, hands ready tasks to agents.
//!
//! A task goes to an agent as a claim plus a message in its item channel, which the dispatcher
//! runs like any other wakeup, so every dispatch limit still applies. The queue only hands out what
//! an agent can start now: it stays within the agent's concurrency and daily turn cap, and skips
//! agents whose recent turns failed.

use std::collections::BTreeSet;
use std::time::Duration;

use bridge_core::{
    BridgeResult, BridgeStore, CloseHandout, DispatchRun, DispatchRunFilter, DispatchRunState,
    HandOutTask, HandoutState, ItemFilter, ItemStatus, PermissionProfile, ReadMessagesFilter,
    WorkQueueHandout, WorkQueueShift, format_timestamp, start_of_utc_day,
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
/// How long a rate limited agent is left alone.
const RATE_LIMIT_BACKOFF_HOURS: i64 = 1;
/// Turns in a row that must fail before an agent gets no more tasks this shift.
const FAILURE_STREAK: usize = 3;
/// Runs read per agent.
const RECENT_RUNS: usize = 200;

/// Why the queue cannot hand out tasks on this hub, whatever the shift says.
///
/// # Errors
/// Returns an error when the store cannot be read.
pub(crate) async fn blocked_reason(
    store: &dyn BridgeStore,
    config: Option<&DispatchConfig>,
) -> BridgeResult<Option<&'static str>> {
    // Work items don't record who asked for them, so with members on the hub the queue can't
    // tell a member's request from the owner's, and a member's needs a work grant.
    if store.hub_has_members().await? {
        return Ok(Some(
            "The work queue is not available on a hub with members yet: tasks don't record who \
             asked for them.",
        ));
    }
    Ok(match config {
        None => Some("The hub is not running its own dispatcher."),
        Some(config) if !config.enabled => Some("The dispatcher is turned off in dispatch.toml."),
        Some(_) => None,
    })
}

/// Settles finished handouts, then hands out what it can. Returns how many tasks were handed out.
///
/// # Errors
/// Returns an error when the store cannot be read or written.
pub async fn run_queue_pass(
    store: &dyn BridgeStore,
    config: Option<&DispatchConfig>,
    now: Timestamp,
) -> BridgeResult<usize> {
    let shift = store.get_work_queue_shift().await?;
    settle(store, shift.as_ref(), now).await?;
    let now_str = format_timestamp(now);
    let Some(shift) = shift.filter(|s| s.is_active(&now_str)) else {
        return Ok(0);
    };
    if blocked_reason(store, config).await?.is_some() || store.get_dispatch_control().await?.paused
    {
        return Ok(0);
    }
    match config {
        Some(config) => hand_out(store, config, &shift, now).await,
        None => Ok(0),
    }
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
async fn settle(
    store: &dyn BridgeStore,
    shift: Option<&WorkQueueShift>,
    now: Timestamp,
) -> BridgeResult<()> {
    let handouts = store
        .list_work_queue_handouts(shift.map(|s| s.id.as_str()))
        .await?;
    for handout in handouts.iter().filter(|h| h.state == HandoutState::Open) {
        let runs = store
            .list_dispatch_runs(None, Some(&handout.agent_id), RECENT_RUNS)
            .await?;
        let outcome = match turn_for(&runs, handout) {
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

fn finished_turn(run: &DispatchRun) -> Option<Ending> {
    use HandoutState::{Finished, Returned};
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
fn is_unwell(runs: &[DispatchRun], shift: &WorkQueueShift, now: Timestamp) -> bool {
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
    config: bridge_dispatch::AgentDispatchConfig,
}

/// The agents that may edit, are well, and are under their limits.
async fn available_workers(
    store: &dyn BridgeStore,
    config: &DispatchConfig,
    shift: &WorkQueueShift,
    handouts: &[WorkQueueHandout],
    now: Timestamp,
) -> BridgeResult<Vec<Worker>> {
    let overrides = store.list_agent_dispatch_settings().await?;
    let day_start = start_of_utc_day(now);
    let mut workers = Vec::new();
    for base in &config.agents {
        let agent = effective_agent_config(base, &overrides);
        if !agent.enabled || agent.permission_profile != PermissionProfile::WorktreeEdit {
            continue;
        }
        let agent_id = agent.agent_id.trim().to_string();
        let runs = store
            .list_dispatch_runs(None, Some(&agent_id), RECENT_RUNS)
            .await?;
        if is_unwell(&runs, shift, now) {
            continue;
        }
        let waiting = handouts
            .iter()
            .filter(|h| h.state == HandoutState::Open && h.agent_id.eq_ignore_ascii_case(&agent_id))
            .filter(|h| turn_for(&runs, h).is_none())
            .count();
        let running = runs.iter().filter(|r| !r.state.is_terminal()).count();
        // Unlimited concurrency still gets one task at a time, so the queue can't flood it.
        let slots = agent.max_concurrent.max(1);
        let mut free = slots.saturating_sub(running + waiting) as u64;
        if agent.daily_turn_cap > 0 {
            let used = store
                .count_daily_dispatch_runs(&agent_id, &day_start)
                .await?;
            free = free.min(agent.daily_turn_cap.saturating_sub(used + waiting as u64));
        }
        if free == 0 {
            continue;
        }
        workers.push(Worker {
            handed: handouts
                .iter()
                .filter(|h| h.shift_id == shift.id && h.agent_id.eq_ignore_ascii_case(&agent_id))
                .count(),
            agent_id,
            free,
            config: agent,
        });
    }
    Ok(workers)
}

async fn hand_out(
    store: &dyn BridgeStore,
    config: &DispatchConfig,
    shift: &WorkQueueShift,
    now: Timestamp,
) -> BridgeResult<usize> {
    let handouts = store.list_work_queue_handouts(Some(&shift.id)).await?;
    let mut workers = available_workers(store, config, shift, &handouts, now).await?;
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
            active_only: true,
            limit: Some(RECENT_RUNS),
            ..DispatchRunFilter::default()
        })
        .await?
        .into_iter()
        .map(|r| r.scope_key)
        .collect();
    let project_settings = store.list_project_dispatch_settings().await?;
    // Handed out but not started yet: each will take a turn from its goal's budget.
    let mut waiting: Vec<String> = handouts
        .iter()
        .filter(|h| h.state == HandoutState::Open)
        .map(|h| item_scope(&h.item_id))
        .filter(|scope| !busy.contains(scope))
        .collect();

    let ready = store
        .list_items(ItemFilter {
            status: Some(ItemStatus::Ready),
            ..ItemFilter::default()
        })
        .await?;
    let mut handed = 0;
    for item in ready {
        let scope = item_scope(&item.id);
        if done.contains(item.id.as_str()) || busy.contains(&scope) {
            continue;
        }
        let Some(project) = config.projects.get(&item.project_slug) else {
            continue;
        };
        let policy =
            EffectiveProjectPolicy::resolve(project, &item.project_slug, &project_settings);
        // A turn that cannot edit cannot do a task.
        if !policy.enabled || !policy.allow_agent_worktree_edit || policy.caps_to_read_only() {
            continue;
        }
        // Spread the work: the agent handed the fewest tasks so far goes first.
        let Some(worker) = workers
            .iter_mut()
            .filter(|w| {
                w.free > 0
                    && w.config.allows_project(&item.project_slug)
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
