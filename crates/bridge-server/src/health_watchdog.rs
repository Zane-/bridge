//! Health watchdog: tells the owner when an agent has gone quiet because it cannot sign in, is
//! rate limited or has used its daily turns, when a turn ran out of time or never ended, when the
//! dispatcher has stopped, and when a change keeps being sent back by review.
//!
//! It only reads the hub's own records, so it works when no agent can run. Alerts are `System`
//! messages with a role the router ignores, so they start no agent turns.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bridge_core::{
    AgentDispatchSettings, AgentRole, BridgeResult, BridgeStore, DispatchControl,
    DispatchRouteFilter, DispatchRun, DispatchRunFilter, DispatchRunState,
    HEALTH_ALERT_EXTERNAL_REF_PREFIX, ItemFilter, ItemStatus, MemberRole, Message, MessageSource,
    PermissionProfile, PostMessage, ReadMessagesFilter, ReviewRecord, ReviewVerdict,
    SYSTEM_AUTHOR_ID, SessionRoute, SessionState, UsageLimit, format_timestamp, parse_timestamp,
};
use bridge_dispatch::resolve_scope;
use jiff::{Timestamp, ToSpan};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::daily_report::{item_line, owner_handles};

const CHECK_INTERVAL: Duration = Duration::from_secs(300);
/// A failed turn older than this no longer says anything about the agent.
const FAILURE_FRESH_HOURS: i64 = 24;
/// Revisions sent back without an approval in between before a change counts as stuck.
const STUCK_ROUNDS: usize = 3;
/// Runs read per agent.
const RECENT_RUNS: usize = 200;
/// How long a message may go unread before the dispatcher counts as stopped. It polls every few
/// seconds, and waits out an interactive listener for up to a quarter of an hour.
const UNREAD_MINUTES: i64 = 20;
/// Allowed on top of an attempt's own time limit, for preparing its workspace and reporting its end.
const TURN_GRACE_MINUTES: i64 = 10;
/// Longest time limit an agent can have, assumed when the hub has not been told the agent's own.
const MAX_TURN_SECS: i64 = 7_200;
/// Silence after which a turn without a time limit is reported.
const UNLIMITED_QUIET_SECS: i64 = 3 * 60 * 60;

/// Text a CLI prints when its credentials are missing, expired or refused, as [`plain_words`].
const SIGN_IN_MARKERS: &[&str] = &[
    "please run /login",
    "not logged in",
    "not signed in",
    "please sign in",
    "sign in required",
    "login required",
    "authentication error",
    "authentication failed",
    "authentication required",
    "unauthenticated",
    "not authenticated",
    "reauthenticate",
    "re authenticate",
    "api error: 401",
    "401 unauthorized",
    "http 401",
    "status 401",
    "invalid api key",
    "invalid x api key",
    "invalid grant",
    "token expired",
    "token has expired",
    "token revoked",
    "token has been revoked",
    "session expired",
    "session has expired",
    "credentials expired",
    "credentials have expired",
];

/// Text a CLI prints when the provider refuses a turn over a usage or rate limit, as
/// [`plain_words`].
const RATE_LIMIT_MARKERS: &[&str] = &[
    "rate limit",
    "api error: 429",
    "http 429",
    "status 429",
    "too many requests",
    "usage limit",
    "session limit",
    "weekly limit",
    "hour limit",
    "hit your limit",
    "quota exceeded",
    "quota limit",
    "out of quota",
    "insufficient quota",
    "exceeded your current quota",
    "exhausted your quota",
    "exhausted your capacity",
    "capacity exhausted",
    "resource exhausted",
    "resourceexhausted",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    SignIn,
    RateLimit,
}

/// Lowercases `text` and spaces out `_` and `-`, so `RATE_LIMIT` and `rate-limit` read alike.
fn plain_words(text: &str) -> String {
    text.to_ascii_lowercase().replace(['_', '-'], " ")
}

pub(crate) fn classify_failure(error: &str) -> Option<Failure> {
    // A full disk is no fault of the provider's.
    let error = plain_words(error).replace("disk quota exceeded", "");
    // These quote the refused command, which may itself mention logging in.
    if error.contains("denied actions") {
        return None;
    }
    let has = |markers: &[&str]| markers.iter().any(|m| error.contains(m));
    if has(SIGN_IN_MARKERS) {
        Some(Failure::SignIn)
    } else if has(RATE_LIMIT_MARKERS) {
        Some(Failure::RateLimit)
    } else {
        None
    }
}

/// Who may read about a problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Audience {
    /// Everyone on the project.
    Project,
    /// Members who may see the project's agent runs, which leaves out viewers.
    RunReaders,
    /// The hub owner alone.
    Owner,
}

/// Something the owner should look at.
pub(crate) struct Problem {
    /// Where to announce it, which [`route`] may move away from where it happened.
    pub(crate) project_slug: String,
    channel: String,
    /// Names one episode, so it is announced once.
    episode: String,
    pub(crate) text: String,
    audience: Audience,
}

/// Returns everything that is certainly wrong as of `now`, each under a project where it may be
/// read. [`find_suspects`] has what a single look cannot settle.
pub(crate) async fn find_problems(
    store: &dyn BridgeStore,
    now: Timestamp,
) -> BridgeResult<Vec<Problem>> {
    let settings = store.list_agent_dispatch_settings().await?;
    let runs = recent_runs(store, &settings).await?;
    let mut problems = failed_agents(&runs, now);
    problems.extend(timed_out_routes(store, &runs, now).await?);
    problems.extend(capped_agents(store, &settings, &runs, now).await?);
    problems.extend(review_loops(store).await?);
    route(store, problems).await
}

/// Returns what looks wrong as of `now` but also does for a moment after the hub restarts or its
/// machine wakes from sleep, until the dispatcher has caught up.
async fn find_suspects(store: &dyn BridgeStore, now: Timestamp) -> BridgeResult<Vec<Problem>> {
    let settings = store.list_agent_dispatch_settings().await?;
    let runs = recent_runs(store, &settings).await?;
    let working: Vec<SessionRoute> = store
        .list_session_routes(DispatchRouteFilter::default())
        .await?
        .into_iter()
        .filter(|route| route.state == SessionState::Working)
        .collect();
    let member_agents = member_handles(store).await?;
    let is_member = |r: &SessionRoute| member_agents.contains(&r.agent_id.to_ascii_lowercase());
    let control = store.get_dispatch_control().await?;
    // A failed turn waits in silence to be tried again while the dispatcher is paused.
    let stuck = if control.paused {
        Vec::new()
    } else {
        stuck_routes(&working, &runs, &settings, resumed_at(&control), now)
    };
    // Members' agents run under their own dispatchers, so they hold up the owner's only by working
    // on the same thing.
    let in_the_way: Vec<&SessionRoute> = working
        .iter()
        .filter(|r| !is_member(r) || r.permission_profile == PermissionProfile::WorktreeEdit)
        .collect();
    let dispatcher = dispatcher_state(
        store,
        &settings,
        &runs,
        &in_the_way,
        &stuck,
        &member_agents,
        now,
    )
    .await?;
    let mut problems: Vec<Problem> = stuck
        .into_iter()
        // A stopped dispatcher strands every turn it ran, so one alert covers them all.
        .filter(|s| matches!(dispatcher, Dispatcher::NotStopped) || is_member(&s.route))
        .map(Stuck::into_problem)
        .collect();
    if let Dispatcher::Stopped(problem) = dispatcher {
        problems.push(problem);
    }
    route(store, problems).await
}

/// Each agent's latest runs, newest first, by lowercase handle. Read per agent, so a busy one
/// cannot crowd out a quiet one.
async fn recent_runs(
    store: &dyn BridgeStore,
    settings: &[AgentDispatchSettings],
) -> BridgeResult<BTreeMap<String, Vec<DispatchRun>>> {
    let latest = store.list_dispatch_runs(None, None, RECENT_RUNS).await?;
    let agents: BTreeSet<String> = settings
        .iter()
        .map(|s| &s.agent_id)
        .chain(latest.iter().map(|r| &r.agent_id))
        .map(|agent| agent.to_ascii_lowercase())
        .collect();
    let mut runs = BTreeMap::new();
    for agent in agents {
        let recent = store
            .list_dispatch_runs(None, Some(&agent), RECENT_RUNS)
            .await?;
        runs.insert(agent, recent);
    }
    Ok(runs)
}

fn ended_at(run: &DispatchRun) -> &str {
    run.finished_at.as_deref().unwrap_or(&run.started_at)
}

/// Agents whose last turn to finish failed to sign in or was rate limited.
fn failed_agents(runs: &BTreeMap<String, Vec<DispatchRun>>, now: Timestamp) -> Vec<Problem> {
    let fresh_after = format_timestamp(now.checked_sub(FAILURE_FRESH_HOURS.hours()).unwrap_or(now));
    runs.values()
        .filter_map(|runs| {
            // Turns overlap, so the last to start is not always the last to finish.
            let run = runs
                .iter()
                .filter(|r| {
                    matches!(
                        r.state,
                        DispatchRunState::Succeeded | DispatchRunState::Failed
                    )
                })
                .max_by_key(|r| (ended_at(r), r.started_at.as_str()))?;
            let at = ended_at(run);
            if run.state != DispatchRunState::Failed || at < fresh_after.as_str() {
                return None;
            }
            let agent = &run.agent_id;
            let (kind, text) = match classify_failure(run.error.as_deref()?)? {
                Failure::SignIn => (
                    "sign-in",
                    format!(
                        "**{agent}** cannot sign in: its last turn failed on authentication. \
                         Sign it in again on the hub machine."
                    ),
                ),
                Failure::RateLimit => (
                    "rate-limit",
                    format!(
                        "**{agent}** is rate limited: its last turn was refused over a usage or \
                         rate limit, and it will keep failing until the limit resets."
                    ),
                ),
            };
            Some(Problem {
                project_slug: run.project_slug.clone(),
                channel: "general".to_string(),
                episode: format!("{kind}:{agent}:{}", day(at)),
                text,
                audience: Audience::RunReaders,
            })
        })
        .collect()
}

/// Conversations whose turns have run out of time since the last one that succeeded. Further
/// timeouts within a day of each other, such as retries, belong to the same episode.
async fn timed_out_routes(
    store: &dyn BridgeStore,
    runs: &BTreeMap<String, Vec<DispatchRun>>,
    now: Timestamp,
) -> BridgeResult<Vec<Problem>> {
    let day_before = |at: &str| {
        let at = parse_timestamp(at).unwrap_or(now);
        format_timestamp(at.checked_sub(FAILURE_FRESH_HOURS.hours()).unwrap_or(at))
    };
    let fresh_after = day_before(&format_timestamp(now));
    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for latest in runs.values().flatten() {
        if latest.state != DispatchRunState::TimedOut
            || ended_at(latest) < fresh_after.as_str()
            || !seen.insert(&latest.route_id)
        {
            continue;
        }
        // The conversation's own runs, so turns elsewhere can't push out where this began.
        let history = store
            .query_dispatch_runs(DispatchRunFilter {
                project_slug: Some(latest.project_slug.clone()),
                agent_id: Some(latest.agent_id.clone()),
                scope_key: Some(latest.scope_key.clone()),
                limit: Some(RECENT_RUNS),
                ..DispatchRunFilter::default()
            })
            .await?;
        let mut first: Option<&DispatchRun> = None;
        // A conversation has one turn at a time, so these are in order, newest first.
        for run in history
            .iter()
            .take_while(|r| r.state != DispatchRunState::Succeeded)
            .filter(|r| r.state == DispatchRunState::TimedOut)
        {
            if first.is_some_and(|f| ended_at(run) < day_before(ended_at(f)).as_str()) {
                break;
            }
            first = Some(run);
        }
        let Some(first) = first else {
            continue;
        };
        problems.push(Problem {
            project_slug: latest.project_slug.clone(),
            channel: "general".to_string(),
            episode: format!("timeout:{}", first.id),
            text: format!(
                "**{}** ran out of time in `{}` of {} and was stopped ({}). Its work there may \
                 be unfinished.",
                latest.agent_id,
                latest.scope_key,
                latest.project_slug,
                latest.error.as_deref().unwrap_or("turn timed out"),
            ),
            audience: Audience::RunReaders,
        });
    }
    Ok(problems)
}

/// A route that says a turn is running long after that turn should have ended.
struct Stuck {
    route: SessionRoute,
    /// Whether the turn had a time limit and is past it, rather than only silent.
    overdue: bool,
}

impl Stuck {
    fn into_problem(self) -> Problem {
        let Self { route, overdue } = self;
        let why = if overdue {
            "has gone past its time limit without a word"
        } else {
            "has shown no activity for hours"
        };
        Problem {
            text: format!(
                "**{}** may be stuck in `{}` of {}: its turn there, started {}, {why}. New \
                 messages there wait until it ends; reset the session to free it.",
                route.agent_id,
                route.scope_key,
                route.project_slug,
                clock(&route.updated_at),
            ),
            episode: format!("stuck-route:{}:{}", route.id, route.updated_at),
            project_slug: route.project_slug,
            channel: "general".to_string(),
            audience: Audience::RunReaders,
        }
    }
}

/// When dispatching was last paused or unpaused. `None` when it never was: a hub whose owner has
/// not run a dispatcher has no record of it, and reports the current time instead.
fn resumed_at(control: &DispatchControl) -> Option<&str> {
    control
        .updated_by
        .is_some()
        .then_some(control.updated_at.as_str())
}

/// The `working` routes whose turn should have ended by now. Every attempt at a turn has a time
/// limit of its own and starts with an event, so time counts from the last sign of life, or from
/// `resumed_at`, when dispatching was last unpaused.
fn stuck_routes(
    working: &[SessionRoute],
    runs: &BTreeMap<String, Vec<DispatchRun>>,
    settings: &[AgentDispatchSettings],
    resumed_at: Option<&str>,
    now: Timestamp,
) -> Vec<Stuck> {
    working
        .iter()
        .filter_map(|route| {
            let limit = time_limit(route, latest_run(route, runs), settings);
            let allowed = limit.map_or(UNLIMITED_QUIET_SECS, |limit| {
                limit + TURN_GRACE_MINUTES * 60
            });
            let resumed = resumed_at.and_then(|at| seconds_since(at, now));
            let quiet = quiet_secs(route, runs, now)?.min(resumed.unwrap_or(i64::MAX));
            (quiet > allowed).then(|| Stuck {
                route: route.clone(),
                overdue: limit.is_some(),
            })
        })
        .collect()
}

/// How long the turn on `route` may take in seconds, or `None` without a limit.
fn time_limit(
    route: &SessionRoute,
    run: Option<&DispatchRun>,
    settings: &[AgentDispatchSettings],
) -> Option<i64> {
    let limit = settings
        .iter()
        .find(|s| s.agent_id.eq_ignore_ascii_case(&route.agent_id))
        .and_then(|s| {
            let secs = i64::try_from(s.turn_timeout_secs?).ok()?;
            // A turn keeps the limit it started with, which a later change hides.
            let changed = s
                .updated_at
                .as_ref()
                .is_some_and(|at| *at > route.updated_at);
            (secs == 0 || !changed).then_some(secs)
        })
        .unwrap_or(MAX_TURN_SECS);
    // The agy driver may follow a blocked command with a second attempt under a fresh limit.
    let attempts = if run.is_some_and(|r| r.runtime == "agy") {
        2
    } else {
        1
    };
    (limit > 0).then_some(limit * attempts)
}

/// Seconds since the turn on `route` last showed any activity.
fn quiet_secs(
    route: &SessionRoute,
    runs: &BTreeMap<String, Vec<DispatchRun>>,
    now: Timestamp,
) -> Option<i64> {
    let run = latest_run(route, runs);
    [
        Some(route.updated_at.as_str()),
        run.map(|r| r.started_at.as_str()),
        run.and_then(|r| r.last_event_at.as_deref()),
    ]
    .into_iter()
    .flatten()
    .filter_map(|at| seconds_since(at, now))
    .min()
}

fn latest_run<'a>(
    route: &SessionRoute,
    runs: &'a BTreeMap<String, Vec<DispatchRun>>,
) -> Option<&'a DispatchRun> {
    runs.get(&route.agent_id.to_ascii_lowercase())?
        .iter()
        .find(|run| run.route_id == route.id)
}

/// What the hub's records say about the owner's dispatcher.
enum Dispatcher {
    /// It is running, or nothing says otherwise.
    NotStopped,
    /// The turn it was last seen on is silent but still within its time limit.
    Undecided,
    Stopped(Problem),
}

/// Whether the owner's dispatcher has stopped reading messages. Its cursor passes every message
/// except one whose turn has yet to end, so an old message past the cursor means it has stopped,
/// unless there is a reason for that message to be waiting.
async fn dispatcher_state(
    store: &dyn BridgeStore,
    settings: &[AgentDispatchSettings],
    runs: &BTreeMap<String, Vec<DispatchRun>>,
    in_the_way: &[&SessionRoute],
    stuck: &[Stuck],
    member_agents: &BTreeSet<String>,
    now: Timestamp,
) -> BridgeResult<Dispatcher> {
    let old = |at: &str| seconds_since(at, now).is_some_and(|secs| secs > UNREAD_MINUTES * 60);
    let control = store.get_dispatch_control().await?;
    // Messages from before a pause ended are read once it has.
    let Some(cursor) = control
        .cursor_seq
        .filter(|_| !control.paused && old(&control.updated_at))
    else {
        return Ok(Dispatcher::NotStopped);
    };
    let unread = store
        .read_messages(ReadMessagesFilter {
            since: Some(cursor),
            limit: Some(1),
            ..ReadMessagesFilter::default()
        })
        .await?;
    let Some(message) = unread.first().filter(|m| old(&m.created_at)) else {
        return Ok(Dispatcher::NotStopped);
    };
    // A live dispatcher ends this message's own turn on time and moves on, even when it fails to
    // tell the hub.
    let own_turn = in_the_way
        .iter()
        .filter(|r| !member_agents.contains(&r.agent_id.to_ascii_lowercase()))
        .find(|r| latest_run(r, runs).is_some_and(|run| run.trigger_seq == message.seq));
    let own_turn_stuck = own_turn.and_then(|r| stuck.iter().find(|s| s.route.id == r.id));
    if !own_turn_stuck.is_some_and(|s| s.overdue) {
        if let Some(route) = own_turn
            && own_turn_stuck.is_none()
            && time_limit(route, latest_run(route, runs), settings).is_some()
            && quiet_secs(route, runs, now).is_some_and(|secs| secs > TURN_GRACE_MINUTES * 60)
        {
            return Ok(Dispatcher::Undecided);
        }
        if waits_for_a_turn(message, in_the_way, stuck, member_agents)
            || may_be_held(store, settings, runs, message, member_agents, now).await?
        {
            return Ok(Dispatcher::NotStopped);
        }
    }
    Ok(Dispatcher::Stopped(Problem {
        project_slug: message.project_slug.clone(),
        channel: "general".to_string(),
        episode: format!("dispatcher:{cursor}"),
        text: format!(
            "The dispatcher seems to have stopped: it has not dealt with any message since {}. \
             Agents will not start turns until it runs again. Check it on the hub machine.",
            clock(&message.created_at)
        ),
        audience: Audience::Owner,
    }))
}

/// Whether a running dispatcher could be holding `message` back until some other turn ends. The
/// owner's turns can each hold it up while they run. A stuck turn or a member's holds back only its
/// own conversation and, if it edits, work it may share, which plain channel talk is not.
fn waits_for_a_turn(
    message: &Message,
    in_the_way: &[&SessionRoute],
    stuck: &[Stuck],
    member_agents: &BTreeSet<String>,
) -> bool {
    let scope = resolve_scope(&message.channel, &message.body).scope_key;
    let on_shared_work = !scope.starts_with("channel:");
    in_the_way.iter().any(|route| {
        let is_member = member_agents.contains(&route.agent_id.to_ascii_lowercase());
        (!is_member && !stuck.iter().any(|s| s.route.id == route.id))
            || (route.project_slug == message.project_slug
                && ((!is_member && route.scope_key == scope)
                    || (on_shared_work
                        && route.permission_profile == PermissionProfile::WorktreeEdit)))
    })
}

/// Whether a running dispatcher could be holding `message` back over a daily or a usage limit.
async fn may_be_held(
    store: &dyn BridgeStore,
    settings: &[AgentDispatchSettings],
    runs: &BTreeMap<String, Vec<DispatchRun>>,
    message: &Message,
    member_agents: &BTreeSet<String>,
    now: Timestamp,
) -> BridgeResult<bool> {
    let control = store.get_dispatch_control().await?;
    if waits_for_a_reset(runs, &control, message, member_agents, now) {
        return Ok(true);
    }
    let now = format_timestamp(now);
    let today = day(&now);
    // Members' limits count whoever the work started from, and only turns on the owner's agents.
    if let Some(origin) = store.message_origin(message.seq).await? {
        for member in store.list_members().await? {
            let Some(limit) = member
                .daily_turn_limit
                .filter(|_| origin.member_ids.contains(&member.id))
            else {
                continue;
            };
            let used = runs
                .iter()
                .filter(|(agent, _)| !member_agents.contains(*agent))
                .flat_map(|(_, runs)| runs)
                .filter(|r| r.state != DispatchRunState::Retired && day(&r.started_at) == today)
                .filter(|r| {
                    r.origin
                        .as_ref()
                        .is_some_and(|o| o.member_ids.contains(&member.id))
                })
                .count();
            // Older turns of today's may be missing from a full list.
            let uncounted = runs
                .iter()
                .filter(|(agent, _)| !member_agents.contains(*agent))
                .any(|(_, runs)| {
                    runs.len() >= RECENT_RUNS
                        && runs.last().is_some_and(|r| day(&r.started_at) == today)
                });
            if uncounted || used >= usize::try_from(limit).unwrap_or(usize::MAX) {
                return Ok(true);
            }
        }
    }
    let scope = resolve_scope(&message.channel, &message.body).scope_key;
    if store
        .goal_budget_spent(&message.project_slug, &scope, Vec::new())
        .await?
    {
        return Ok(true);
    }
    let day_start = format!("{today}T00:00:00.000Z");
    let presence = store.list_agents().await?;
    for agent in settings {
        let cap = agent.daily_turn_cap.unwrap_or(0);
        let mut names = vec![agent.agent_id.as_str()];
        names.extend(
            presence
                .iter()
                .filter(|p| p.agent_id.eq_ignore_ascii_case(&agent.agent_id))
                .map(|p| p.display_name.trim()),
        );
        if cap > 0
            && names.iter().any(|name| {
                message.mentions.iter().any(|m| {
                    let handle = m.trim();
                    handle.eq_ignore_ascii_case("all") || handle.eq_ignore_ascii_case(name)
                })
            })
            && store
                .count_daily_dispatch_runs(&agent.agent_id, &day_start)
                .await?
                >= cap
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a usage limit that refused one of the owner's agents may still hold `message` back, or
/// did until so recently that the dispatcher is catching up.
fn waits_for_a_reset(
    runs: &BTreeMap<String, Vec<DispatchRun>>,
    control: &DispatchControl,
    message: &Message,
    member_agents: &BTreeSet<String>,
    now: Timestamp,
) -> bool {
    let held_until = now
        .checked_sub(UNREAD_MINUTES.minutes())
        .unwrap_or(Timestamp::MIN);
    let scope = resolve_scope(&message.channel, &message.body).scope_key;
    runs.iter()
        .filter(|(agent, _)| !member_agents.contains(*agent))
        .flat_map(|(_, runs)| UsageLimit::standing(runs, control))
        .any(|(run, limit)| {
            limit.resets_at > held_until
                // Whom a message wakes is more than its mentions say, so any agent's limit counts.
                && (limit.stops_every_turn()
                    || (run.project_slug == message.project_slug && run.scope_key == scope))
        })
}

/// Lowercase handles that belong to members rather than the hub owner.
async fn member_handles(store: &dyn BridgeStore) -> BridgeResult<BTreeSet<String>> {
    Ok(store
        .list_tokens()
        .await?
        .into_iter()
        .filter(|t| t.member_id.is_some())
        .map(|t| t.agent_id.to_ascii_lowercase())
        .collect())
}

fn seconds_since(at: &str, now: Timestamp) -> Option<i64> {
    Some(now.as_second() - parse_timestamp(at).ok()?.as_second())
}

/// `2026-12-29 05:24 UTC`, from an RFC 3339 UTC timestamp.
fn clock(at: &str) -> String {
    format!("{} UTC", at.get(..16).unwrap_or(at).replace('T', " "))
}

/// Agents that have used today's turns, so the dispatcher holds any further ones.
async fn capped_agents(
    store: &dyn BridgeStore,
    settings: &[AgentDispatchSettings],
    runs: &BTreeMap<String, Vec<DispatchRun>>,
    now: Timestamp,
) -> BridgeResult<Vec<Problem>> {
    let now = format_timestamp(now);
    let today = day(&now);
    let day_start = format!("{today}T00:00:00.000Z");
    let mut problems = Vec::new();
    for settings in settings {
        let cap = settings.daily_turn_cap.unwrap_or(0);
        if cap == 0 || settings.enabled == Some(false) {
            continue;
        }
        let agent = &settings.agent_id;
        if store.count_daily_dispatch_runs(agent, &day_start).await? < cap {
            continue;
        }
        let Some(run) = runs
            .get(&agent.to_ascii_lowercase())
            .and_then(|runs| runs.first())
        else {
            continue;
        };
        problems.push(Problem {
            project_slug: run.project_slug.clone(),
            channel: "general".to_string(),
            // A raised cap can be used up on the same day.
            episode: format!("turn-cap:{agent}:{today}:{cap}"),
            text: format!(
                "**{agent}** has used all {cap} of today's turns. New turns are held until \
                 00:00 UTC; raise the cap in Settings to run them now."
            ),
            audience: Audience::Owner,
        });
    }
    Ok(problems)
}

/// Open work that review has sent back [`STUCK_ROUNDS`] times or more.
async fn review_loops(store: &dyn BridgeStore) -> BridgeResult<Vec<Problem>> {
    let mut problems = Vec::new();
    for item in store.list_items(ItemFilter::default()).await? {
        if !matches!(
            item.status,
            ItemStatus::InProgress | ItemStatus::InReview | ItemStatus::ChangesRequested
        ) {
            continue;
        }
        let reviews = store.list_reviews(&item.id).await?;
        let sent_back = sent_back_revisions(&reviews);
        let Some(first) = sent_back.first() else {
            continue;
        };
        if sent_back.len() < STUCK_ROUNDS {
            continue;
        }
        problems.push(Problem {
            project_slug: item.project_slug.clone(),
            channel: format!("item:{}", item.id),
            episode: format!("review-loop:{}:{first}", item.id),
            text: format!(
                "{} has had changes requested on {} revisions without an approval. It may be \
                 stuck.",
                item_line(&item),
                sent_back.len()
            ),
            audience: Audience::Project,
        });
    }
    Ok(problems)
}

/// The revisions review has sent back since the last approval, oldest first.
fn sent_back_revisions(reviews: &[ReviewRecord]) -> Vec<&str> {
    let mut ordered: Vec<&ReviewRecord> = reviews.iter().collect();
    ordered.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    let mut seen = BTreeSet::new();
    let mut revisions = Vec::new();
    for review in ordered {
        match review.verdict {
            ReviewVerdict::Approved => {
                seen.clear();
                revisions.clear();
            }
            ReviewVerdict::ChangesRequested => {
                if seen.insert(review.head_sha.as_str()) {
                    revisions.push(review.head_sha.as_str());
                }
            }
            ReviewVerdict::Commented => {}
        }
    }
    revisions
}

/// The `YYYY-MM-DD` of an RFC 3339 UTC timestamp.
fn day(at: &str) -> &str {
    at.get(..10).unwrap_or(at)
}

/// Puts each problem under a project where everyone may read it. Agent trouble in a project with
/// members goes to one without any if possible, since only the owner can act on it. Problems with
/// nowhere to go are logged and dropped.
async fn route(store: &dyn BridgeStore, problems: Vec<Problem>) -> BridgeResult<Vec<Problem>> {
    if problems.is_empty() {
        return Ok(problems);
    }
    let memberships = store.list_project_memberships(None, None).await?;
    let owner_only = |slug: &str| !memberships.iter().any(|m| m.project_slug == slug);
    let has_viewers = |slug: &str| {
        memberships
            .iter()
            .any(|m| m.project_slug == slug && m.role == MemberRole::Viewer)
    };
    let private = store
        .list_projects()
        .await?
        .into_iter()
        .map(|p| p.slug)
        .find(|slug| owner_only(slug));
    let mut routed = Vec::new();
    for mut problem in problems {
        let slug = &problem.project_slug;
        if problem.audience != Audience::Project && !owner_only(slug) {
            if let Some(private) = &private {
                problem.project_slug.clone_from(private);
            } else if problem.audience == Audience::Owner || has_viewers(slug) {
                warn!(
                    episode = %problem.episode,
                    "not announcing agent trouble: every project has members who may not see it"
                );
                continue;
            }
        }
        routed.push(problem);
    }
    Ok(routed)
}

/// Announces each problem that has not been announced yet, returning how many were posted.
///
/// `suspected` carries episodes from one check to the next: what a single look cannot settle is
/// announced only when the check before saw it too.
///
/// # Errors
/// Returns an error when the store cannot be read or written.
pub async fn publish_health_alerts(
    store: &dyn BridgeStore,
    now: Timestamp,
    suspected: &mut BTreeSet<String>,
) -> BridgeResult<usize> {
    let mut posted = announce(store, find_problems(store, now).await?).await?;
    let before = std::mem::take(suspected);
    let mut suspects = find_suspects(store, now).await?;
    suspected.extend(suspects.iter().map(|p| p.episode.clone()));
    suspects.retain(|p| before.contains(&p.episode));
    posted += announce(store, suspects).await?;
    Ok(posted)
}

async fn announce(store: &dyn BridgeStore, problems: Vec<Problem>) -> BridgeResult<usize> {
    let mut posted = 0;
    for problem in problems {
        let external_ref = format!("{HEALTH_ALERT_EXTERNAL_REF_PREFIX}{}", problem.episode);
        if store
            .message_exists_by_external_ref(MessageSource::System, &external_ref)
            .await?
        {
            continue;
        }
        let mentions = owner_handles(store).await?;
        let greeting: String = mentions.iter().flat_map(|h| ["@", h, " "]).collect();
        store
            .post_message(PostMessage {
                project_slug: problem.project_slug,
                channel: problem.channel,
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_display: Some("Bridge".to_string()),
                // The router starts turns only for hub messages with the `Agent` role.
                author_role: Some(AgentRole::ReadOnly),
                body: format!("{greeting}{}", problem.text),
                mentions,
                source: MessageSource::System,
                external_ref: Some(external_ref),
            })
            .await?;
        info!(episode = %problem.episode, "posted health alert");
        posted += 1;
    }
    Ok(posted)
}

/// Checks every few minutes until `shutdown_rx` signals `true`.
pub async fn run_health_watchdog(
    store: Arc<dyn BridgeStore>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut tick = tokio::time::interval(CHECK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut suspected = BTreeSet::new();
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tick.tick() => {
                let now = Timestamp::now();
                if let Err(err) =
                    publish_health_alerts(store.as_ref(), now, &mut suspected).await
                {
                    warn!(error = %err, "health watchdog check failed; will retry");
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn failures_are_told_apart_by_what_the_cli_printed() {
        for (error, expected) in [
            ("Invalid API key · Please run /login", Some(Failure::SignIn)),
            (
                "API Error: 401 {\"type\":\"authentication_error\"}",
                Some(Failure::SignIn),
            ),
            ("OAuth token has expired", Some(Failure::SignIn)),
            (
                "You've hit your session limit · resets 3pm",
                Some(Failure::RateLimit),
            ),
            ("429 RESOURCE_EXHAUSTED", Some(Failure::RateLimit)),
            (
                "rpc error: code = ResourceExhausted desc = try later",
                Some(Failure::RateLimit),
            ),
            (
                "You have exhausted your capacity on this model",
                Some(Failure::RateLimit),
            ),
            ("rate-limit reached", Some(Failure::RateLimit)),
            (
                "You've hit your 5-hour limit · resets 8:57am (UTC)",
                Some(Failure::RateLimit),
            ),
            ("Disk quota exceeded (os error 122)", None),
            ("oauth2: \"invalid_grant\"", Some(Failure::SignIn)),
            ("authentication_failed", Some(Failure::SignIn)),
            ("Please re-authenticate", Some(Failure::SignIn)),
            (
                "agy turn aborted on denied_actions: command(gh auth) not logged in",
                None,
            ),
            ("error[E0401]: cannot find type", None),
            ("turn timed out after 900s", None),
        ] {
            assert_eq!(classify_failure(error), expected, "{error}");
        }
    }

    #[test]
    fn each_attempt_at_a_turn_gets_the_time_limit_again() {
        let route: SessionRoute = serde_json::from_value(serde_json::json!({
            "id": "rt", "agent_id": "opus-mac", "project_slug": "penny", "scope_key": "thread:a",
            "reply_channel": "thread:a", "runtime": "claude", "session_id": "", "cwd": "/tmp",
            "state": "working", "permission_profile": "read_review_reply", "turn_count": 0,
            "consecutive_agent_turns": 0, "last_dispatched_seq": 0,
            "created_at": "2026-12-29T01:00:00.000Z", "updated_at": "2026-12-29T01:00:00.000Z"
        }))
        .unwrap();
        // The first attempt ran out of time at 01:30, and the next started at 01:31.
        let run: DispatchRun = serde_json::from_value(serde_json::json!({
            "id": "run", "route_id": "rt", "agent_id": "opus-mac", "project_slug": "penny",
            "scope_key": "thread:a", "trigger_seq": 1, "trigger_source": "web",
            "trigger_author_id": "zane", "state": "running", "worker_id": "w",
            "started_at": "2026-12-29T01:00:00.000Z", "last_event_at": "2026-12-29T01:31:00.000Z"
        }))
        .unwrap();
        let settings = AgentDispatchSettings {
            agent_id: "opus-mac".to_string(),
            turn_timeout_secs: Some(1800),
            ..AgentDispatchSettings::default()
        };
        let runs = BTreeMap::from([("opus-mac".to_string(), vec![run])]);
        let stuck_at = |at: &str| {
            let resumed_at = Some("2026-12-29T00:00:00.000Z");
            let now = parse_timestamp(at).unwrap();
            let working = std::slice::from_ref(&route);
            let settings = std::slice::from_ref(&settings);
            !stuck_routes(working, &runs, settings, resumed_at, now).is_empty()
        };
        assert!(!stuck_at("2026-12-29T02:05:00.000Z"));
        assert!(stuck_at("2026-12-29T02:12:00.000Z"));
    }

    #[test]
    fn a_hub_without_a_dispatcher_record_was_never_paused() {
        let mut control = DispatchControl {
            paused: false,
            updated_at: "2026-12-29T01:00:00.000Z".to_string(),
            updated_by: None,
            cursor_seq: None,
        };
        assert_eq!(resumed_at(&control), None);
        control.updated_by = Some("zane".to_string());
        assert_eq!(resumed_at(&control), Some("2026-12-29T01:00:00.000Z"));
    }
}
