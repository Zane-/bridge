//! Health watchdog: tells the owner when an agent has gone quiet because it cannot sign in, is
//! rate limited or has used its daily turns, and when a change keeps being sent back by review.
//!
//! It only reads the hub's own records, so it works when no agent can run. Alerts are `System`
//! messages with a role the router ignores, so they start no agent turns.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bridge_core::{
    AgentDispatchSettings, AgentRole, BridgeResult, BridgeStore, DispatchRun, DispatchRunState,
    HEALTH_ALERT_EXTERNAL_REF_PREFIX, ItemFilter, ItemStatus, MemberRole, MessageSource,
    PostMessage, ReviewRecord, ReviewVerdict, SYSTEM_AUTHOR_ID, format_timestamp,
};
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
    let error = plain_words(error);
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

/// Returns everything that is wrong as of `now`, each under a project where it may be read.
pub(crate) async fn find_problems(
    store: &dyn BridgeStore,
    now: Timestamp,
) -> BridgeResult<Vec<Problem>> {
    let settings = store.list_agent_dispatch_settings().await?;
    let runs = recent_runs(store, &settings).await?;
    let mut problems = failed_agents(&runs, now);
    problems.extend(capped_agents(store, &settings, &runs, now).await?);
    problems.extend(review_loops(store).await?);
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
/// # Errors
/// Returns an error when the store cannot be read or written.
pub async fn publish_health_alerts(store: &dyn BridgeStore, now: Timestamp) -> BridgeResult<usize> {
    let mut posted = 0;
    for problem in find_problems(store, now).await? {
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
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tick.tick() => {
                if let Err(err) = publish_health_alerts(store.as_ref(), Timestamp::now()).await {
                    warn!(error = %err, "health watchdog check failed; will retry");
                }
            }
        }
    }
}

#[cfg(test)]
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
}
