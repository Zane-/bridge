//! Health watchdog: tells the owner when an agent has gone quiet because it cannot sign in, is
//! rate limited or has used its daily turns, and when a change keeps being sent back by review.
//!
//! It only reads the hub's own records, so it works when no agent can run. Alerts are `System`
//! messages with a role the router ignores, so they start no agent turns.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bridge_core::{
    AgentRole, BridgeResult, BridgeStore, DispatchRun, DispatchRunState,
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
const RECENT_RUNS: usize = 200;

/// Text a CLI prints when its credentials are missing, expired or refused.
const SIGN_IN_MARKERS: &[&str] = &[
    "please run /login",
    "not logged in",
    "please sign in",
    "login required",
    "authentication_error",
    "api error: 401",
    "401 unauthorized",
    "unauthenticated",
    "invalid api key",
    "invalid x-api-key",
    "token has expired",
    "token has been revoked",
    "session has expired",
];

/// Text a CLI prints when the provider refuses a turn over a usage or rate limit.
const RATE_LIMIT_MARKERS: &[&str] = &[
    "rate limit",
    "rate_limit",
    "api error: 429",
    "too many requests",
    "usage limit",
    "session limit",
    "weekly limit",
    "hit your limit",
    "quota exceeded",
    "resource_exhausted",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    SignIn,
    RateLimit,
}

fn classify_failure(error: &str) -> Option<Failure> {
    let error = error.to_ascii_lowercase();
    // These quote the refused command, which may itself mention logging in.
    if error.contains("denied_actions") {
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

/// Something the owner should look at.
pub(crate) struct Problem {
    pub(crate) project_slug: String,
    channel: String,
    /// Names one episode, so it is announced once.
    episode: String,
    pub(crate) text: String,
    /// `true` when it reveals agent runs, which project viewers may not see.
    pub(crate) about_agent: bool,
}

/// Returns everything that is wrong as of `now`.
pub(crate) async fn find_problems(
    store: &dyn BridgeStore,
    now: Timestamp,
) -> BridgeResult<Vec<Problem>> {
    let runs = store.list_dispatch_runs(None, None, RECENT_RUNS).await?;
    let mut problems = failed_agents(&runs, now);
    problems.extend(capped_agents(store, &runs, now).await?);
    problems.extend(review_loops(store).await?);
    Ok(problems)
}

/// Agents whose latest finished turn failed to sign in or was rate limited. `runs` is newest first.
fn failed_agents(runs: &[DispatchRun], now: Timestamp) -> Vec<Problem> {
    let fresh_after = format_timestamp(now.checked_sub(FAILURE_FRESH_HOURS.hours()).unwrap_or(now));
    let mut latest = BTreeMap::new();
    for run in runs {
        if matches!(
            run.state,
            DispatchRunState::Succeeded | DispatchRunState::Failed
        ) {
            latest
                .entry(run.agent_id.to_ascii_lowercase())
                .or_insert(run);
        }
    }
    latest
        .into_values()
        .filter_map(|run| {
            let at = run.finished_at.as_deref().unwrap_or(&run.started_at);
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
                about_agent: true,
            })
        })
        .collect()
}

/// Agents that have used today's turns, so the dispatcher holds any further ones.
async fn capped_agents(
    store: &dyn BridgeStore,
    runs: &[DispatchRun],
    now: Timestamp,
) -> BridgeResult<Vec<Problem>> {
    let now = format_timestamp(now);
    let today = day(&now);
    let day_start = format!("{today}T00:00:00.000Z");
    let mut problems = Vec::new();
    for settings in store.list_agent_dispatch_settings().await? {
        let cap = settings.daily_turn_cap.unwrap_or(0);
        if cap == 0 || settings.enabled == Some(false) {
            continue;
        }
        let agent = settings.agent_id;
        if store.count_daily_dispatch_runs(&agent, &day_start).await? < cap {
            continue;
        }
        let Some(run) = runs
            .iter()
            .find(|r| r.agent_id.eq_ignore_ascii_case(&agent))
        else {
            continue;
        };
        problems.push(Problem {
            project_slug: run.project_slug.clone(),
            channel: "general".to_string(),
            episode: format!("turn-cap:{agent}:{today}"),
            text: format!(
                "**{agent}** has used all {cap} of today's turns. New turns are held until \
                 00:00 UTC; raise the cap in Settings to run them now."
            ),
            about_agent: true,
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
            about_agent: false,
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

/// Whether anyone can read `project_slug` without being allowed to see its agent runs.
pub(crate) async fn has_viewers(store: &dyn BridgeStore, project_slug: &str) -> BridgeResult<bool> {
    Ok(store
        .list_project_memberships(None, Some(project_slug))
        .await?
        .iter()
        .any(|m| m.role == MemberRole::Viewer))
}

/// Where to announce `problem`: its own project, or for agent trouble in a project with viewers,
/// another project without any.
async fn alert_target(
    store: &dyn BridgeStore,
    problem: &Problem,
) -> BridgeResult<Option<(String, String)>> {
    if !problem.about_agent || !has_viewers(store, &problem.project_slug).await? {
        return Ok(Some((
            problem.project_slug.clone(),
            problem.channel.clone(),
        )));
    }
    for project in store.list_projects().await? {
        if !has_viewers(store, &project.slug).await? {
            return Ok(Some((project.slug, "general".to_string())));
        }
    }
    Ok(None)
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
        let Some((project_slug, channel)) = alert_target(store, &problem).await? else {
            warn!(
                episode = %problem.episode,
                "not announcing agent trouble: every project has viewers"
            );
            continue;
        };
        let mentions = owner_handles(store).await?;
        let greeting: String = mentions.iter().flat_map(|h| ["@", h, " "]).collect();
        store
            .post_message(PostMessage {
                project_slug,
                channel,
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
