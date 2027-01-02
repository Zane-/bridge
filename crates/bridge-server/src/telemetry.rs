//! Event-backed live agent status and freshness telemetry derivation.
//!
//! Every agent's state is derived strictly from server-observed, timestamped events
//! (typing indicators, dispatch runs, live `bridge_wait` waiters, messages, reviews,
//! non-expired item claims, and non-expired resource locks) — never from self-reported
//! status strings. An agent holding a lease, working route, or running dispatch turn
//! that goes silent past the freshness window degrades automatically to [`DerivedAgentState::Silent`]
//! so a silent agent can never retain an active working badge.

use std::collections::BTreeMap;

use bridge_core::{
    ActiveWaiter, AgentPresence, DispatchRun, DispatchRunState, ItemStatus, Message, ModelFamily,
    ResourceLock, ReviewRecord, SessionRoute, SessionState, TypingIndicator, WorkItem,
    format_timestamp, is_expired, known_model_family, parse_timestamp,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::review_summary::{MarkState, ReviewSummary};

/// Maximum silence window (seconds) before a working run, working route, or held lease
/// degrades from `working` to `silent` (`stale = true`).
pub const WORKING_SILENCE_THRESHOLD_SECS: i64 = 300;

/// Maximum inactivity age (seconds) before an idle agent degrades to `offline`.
pub const IDLE_OFFLINE_THRESHOLD_SECS: i64 = 900;

/// Server-derived operational state for an agent, ordered by urgency for UI sorting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DerivedAgentState {
    /// Actively working based on fresh server-observed activity.
    Working = 0,
    /// Blocked on human input in at least one routed session.
    NeedsInput = 1,
    /// Holds a lease/working route/running turn but has gone silent past the freshness threshold.
    Silent = 2,
    /// Actively parked on `bridge_wait` listening for mentions/events.
    Listening = 3,
    /// Recent server-observed activity within the idle window, no active work in flight.
    Idle = 4,
    /// No recent server-observed activity.
    Offline = 5,
}

/// Complete event-backed telemetry snapshot for one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTelemetry {
    /// Agent handle (e.g. `"gemini-dev"`, `"claude-dev"`).
    pub agent_id: String,
    /// Human-friendly display name.
    pub display_name: String,
    /// Configured model identifier, if any.
    pub model: Option<String>,
    /// Execution environment (e.g. `"antigravity"`, `"claude-code"`).
    pub environment: Option<String>,
    /// Avatar URL, if configured.
    pub avatar_url: Option<String>,
    /// Event-derived state (never copied from self-reported status text).
    pub state: DerivedAgentState,
    /// `true` when the agent has active work/leases but has gone silent past the decay window.
    pub stale: bool,
    /// Human-readable evidence summary backing `state`.
    pub reason: String,
    /// Event kind that produced `last_event_at` (`"typing"`, `"dispatch_run"`, `"message"`,
    /// `"review"`, `"claim"`, `"lock"`, `"waiter"`, `"presence"`, or `"none"`).
    pub last_event_kind: String,
    /// RFC 3339 timestamp of the newest authoritative event for this agent.
    pub last_event_at: Option<String>,
    /// Non-negative elapsed seconds since `last_event_at` at `computed_at`.
    pub last_event_age_secs: Option<i64>,
    /// Active working scope label when typing or running (e.g. `"orbit/#reviews"`).
    pub active_scope: Option<String>,
    /// Number of non-expired item claims currently held by this agent.
    pub claimed_items: usize,
    /// Number of non-expired resource locks currently held by this agent.
    pub held_locks: usize,
    /// Number of currently running dispatch runs owned by this agent.
    pub running_runs: usize,
    /// Number of routed sessions currently waiting on human input.
    pub needs_input_routes: usize,
    /// Number of open PRs in the review queue awaiting this agent's model family.
    pub review_queue_count: usize,
    /// `true` when this agent has a fresh `bridge_wait` waiter parked on the hub.
    pub listening: bool,
}

/// Borrowed inputs collected from the store to derive [`AgentTelemetry`] deterministically.
pub struct TelemetryInputs<'a> {
    /// Current authoritative server timestamp.
    pub now: Timestamp,
    /// Registered agent records.
    pub agents: &'a [AgentPresence],
    /// Recent messages across projects.
    pub messages: &'a [Message],
    /// All work items (for active claims and review-queue counts).
    pub items: &'a [WorkItem],
    /// Precomputed review summaries keyed by item ID.
    pub review_summaries: &'a BTreeMap<String, ReviewSummary>,
    /// Recent review records.
    pub reviews: &'a [ReviewRecord],
    /// Active resource locks.
    pub locks: &'a [ResourceLock],
    /// Active typing indicators.
    pub typing: &'a [TypingIndicator],
    /// Routed dispatcher sessions.
    pub routes: &'a [SessionRoute],
    /// Recent dispatch runs.
    pub runs: &'a [DispatchRun],
    /// Optional project filter; when set, every telemetry signal (typing, messages, reviews,
    /// runs, claims, locks, routes, project-scoped waiters, and review queue counts) is scoped
    /// strictly to that project so activity from other projects never bleeds across.
    pub project_slug: Option<&'a str>,
    /// Live `bridge_wait` waiters.
    pub waiters: &'a [ActiveWaiter],
}

#[derive(Debug, Clone)]
struct LatestEvent {
    kind: &'static str,
    at_raw: String,
    at_ts: Timestamp,
}

impl LatestEvent {
    fn observe_ts(&mut self, kind: &'static str, raw: String, ts: Timestamp) {
        // Strictly greater preserves priority order (typing > message > review > run > claim > lock)
        // when two events land on the same millisecond.
        if ts > self.at_ts {
            self.kind = kind;
            self.at_raw = raw;
            self.at_ts = ts;
        }
    }
}

fn observe_opt(slot: &mut Option<LatestEvent>, kind: &'static str, raw: &str) {
    let Ok(ts) = parse_timestamp(raw) else {
        return;
    };
    observe_ts(slot, kind, raw.to_string(), ts);
}

fn observe_ts(slot: &mut Option<LatestEvent>, kind: &'static str, raw: String, ts: Timestamp) {
    match slot {
        Some(existing) => existing.observe_ts(kind, raw, ts),
        None => {
            *slot = Some(LatestEvent {
                kind,
                at_raw: raw,
                at_ts: ts,
            });
        }
    }
}

fn is_not_expired(raw: &str, now: Timestamp) -> bool {
    // Fail closed: unparseable expiry is treated as expired.
    !is_expired(raw, now).unwrap_or(true)
}

fn age_secs_at(now: Timestamp, ts: Timestamp) -> i64 {
    now.duration_since(ts).as_secs().max(0)
}

fn format_compact_age(secs: i64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3_600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

fn non_empty_opt(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Review-summary slot (`gemini` / `claude`) for an agent, using the shared model-family rules
/// first and the handle only as a display hint when the model is unknown.
fn agent_family_slot(model: &str, agent_id: &str) -> Option<&'static str> {
    let slot_for = |family: ModelFamily| match family {
        ModelFamily::Google => Some("gemini"),
        ModelFamily::Anthropic => Some("claude"),
        ModelFamily::OpenAi => None,
    };
    if let Some(family) = known_model_family(model) {
        return slot_for(family);
    }
    let handle = agent_id.trim().to_ascii_lowercase();
    known_model_family(&handle).and_then(slot_for)
}

fn is_item_ready_for_agent_review(
    agent: &AgentPresence,
    item: &WorkItem,
    summary: &ReviewSummary,
    project_slug: Option<&str>,
) -> bool {
    if let Some(slug) = project_slug
        && !item.project_slug.eq_ignore_ascii_case(slug)
    {
        return false;
    }
    if item.archived_at.is_some() || item.is_draft || summary.is_draft {
        return false;
    }
    // Only count items explicitly ready for review (or approved items whose head moved stale).
    // Never count backlog, ready, in_progress, blocked, changes_requested, merged, or closed items.
    if !matches!(item.status, ItemStatus::InReview | ItemStatus::Approved) {
        return false;
    }
    // A non-PR task claimed/implemented by this agent isn't owed a self-review by the same agent.
    if item.pr_number.is_none()
        && item
            .assignee_id
            .as_deref()
            .is_some_and(|a| a.eq_ignore_ascii_case(&agent.agent_id))
    {
        return false;
    }
    true
}

fn count_pending_reviews_for_agent(
    agent: &AgentPresence,
    items: &[WorkItem],
    summaries: &BTreeMap<String, ReviewSummary>,
    project_slug: Option<&str>,
) -> usize {
    let Some(slot) = agent_family_slot(&agent.model, &agent.agent_id) else {
        return 0;
    };
    items
        .iter()
        .filter(|item| {
            let Some(summary) = summaries.get(&item.id) else {
                return false;
            };
            if !is_item_ready_for_agent_review(agent, item, summary, project_slug) {
                return false;
            }
            let mark = if slot == "gemini" {
                &summary.review_marks.gemini
            } else {
                &summary.review_marks.claude
            };
            matches!(mark.state, MarkState::Waiting | MarkState::Stale)
        })
        .count()
}

fn format_scope(project_slug: &str, scope: &str) -> String {
    if scope.starts_with("thread:") {
        format!("{project_slug}/thread")
    } else if let Some(rest) = scope.strip_prefix("channel:") {
        format!("{project_slug}/#{rest}")
    } else if let Some(rest) = scope.strip_prefix("pr:") {
        format!("{project_slug}/PR #{rest}")
    } else if scope.starts_with('#') {
        format!("{project_slug}/{scope}")
    } else {
        format!("{project_slug}/#{scope}")
    }
}

fn is_active_claim(item: &WorkItem, agent_id: &str, now: Timestamp) -> bool {
    if matches!(item.status, ItemStatus::Merged | ItemStatus::Closed) {
        return false;
    }
    let Some(assignee) = item.assignee_id.as_deref() else {
        return false;
    };
    if !assignee.eq_ignore_ascii_case(agent_id) {
        return false;
    }
    match item.lease_expires_at.as_deref() {
        Some(exp) => is_not_expired(exp, now),
        None => item.status == ItemStatus::InProgress,
    }
}

fn is_active_lock(lock: &ResourceLock, agent_id: &str, now: Timestamp) -> bool {
    lock.holder_id.eq_ignore_ascii_case(agent_id) && is_not_expired(&lock.expires_at, now)
}

fn is_live_waiter(waiter: &ActiveWaiter, agent_id: &str, now: Timestamp) -> bool {
    if !waiter.agent_id.eq_ignore_ascii_case(agent_id) {
        return false;
    }
    waiter.active || is_not_expired(&waiter.grace_until, now)
}

#[allow(clippy::too_many_lines)]
fn derive_single_agent(agent: &AgentPresence, inputs: &TelemetryInputs<'_>) -> AgentTelemetry {
    let aid = agent.agent_id.as_str();
    let now = inputs.now;
    let matches_project = |slug: &str| {
        inputs
            .project_slug
            .is_none_or(|target| slug.eq_ignore_ascii_case(target))
    };

    // 1. Collect authoritative timestamped signals for this agent (strictly scoped to
    // `inputs.project_slug` when present).
    let mut latest_work_signal: Option<LatestEvent> = None;
    let mut latest_any_event: Option<LatestEvent> = None;

    let active_typing = inputs.typing.iter().find(|t| {
        matches_project(&t.project_slug)
            && t.agent_id.eq_ignore_ascii_case(aid)
            && is_not_expired(&t.expires_at, now)
    });
    if active_typing.is_some() {
        let now_str = format_timestamp(now);
        observe_ts(&mut latest_work_signal, "typing", now_str.clone(), now);
        observe_ts(&mut latest_any_event, "typing", now_str, now);
    }

    for msg in inputs.messages {
        if matches_project(&msg.project_slug) && msg.author_id.eq_ignore_ascii_case(aid) {
            observe_opt(&mut latest_work_signal, "message", &msg.created_at);
            observe_opt(&mut latest_any_event, "message", &msg.created_at);
        }
    }

    let project_item_ids: Option<std::collections::BTreeSet<&str>> =
        inputs.project_slug.map(|_| {
            inputs
                .items
                .iter()
                .filter(|item| matches_project(&item.project_slug))
                .map(|item| item.id.as_str())
                .collect()
        });
    for rev in inputs.reviews {
        if let Some(ref allowed_ids) = project_item_ids
            && !allowed_ids.contains(rev.item_id.as_str())
        {
            continue;
        }
        if rev.reviewer_id.eq_ignore_ascii_case(aid) {
            observe_opt(&mut latest_work_signal, "review", &rev.created_at);
            observe_opt(&mut latest_any_event, "review", &rev.created_at);
        }
    }

    let running_runs: Vec<&DispatchRun> = inputs
        .runs
        .iter()
        .filter(|r| {
            matches_project(&r.project_slug)
                && r.agent_id.eq_ignore_ascii_case(aid)
                && r.state == DispatchRunState::Running
        })
        .collect();
    for run in &running_runs {
        observe_opt(&mut latest_work_signal, "dispatch_run", &run.started_at);
        observe_opt(&mut latest_any_event, "dispatch_run", &run.started_at);
        if let Some(ev_at) = run.last_event_at.as_deref() {
            observe_opt(&mut latest_work_signal, "run_event", ev_at);
            observe_opt(&mut latest_any_event, "run_event", ev_at);
        }
    }
    for run in inputs.runs {
        if matches_project(&run.project_slug)
            && run.agent_id.eq_ignore_ascii_case(aid)
            && let Some(fin) = run.finished_at.as_deref()
        {
            observe_opt(&mut latest_any_event, "dispatch_run", fin);
        }
    }

    let claimed_items: Vec<&WorkItem> = inputs
        .items
        .iter()
        .filter(|item| matches_project(&item.project_slug) && is_active_claim(item, aid, now))
        .collect();
    for item in &claimed_items {
        if let Some(claimed_at) = item.claimed_at.as_deref() {
            observe_opt(&mut latest_any_event, "claim", claimed_at);
        }
    }

    let held_locks: Vec<&ResourceLock> = inputs
        .locks
        .iter()
        .filter(|lock| matches_project(&lock.project_slug) && is_active_lock(lock, aid, now))
        .collect();
    for lock in &held_locks {
        observe_opt(&mut latest_any_event, "lock", &lock.acquired_at);
    }

    let fresh_waiter = inputs.waiters.iter().find(|w| {
        w.project_slug.as_deref().is_none_or(matches_project) && is_live_waiter(w, aid, now)
    });
    if let Some(waiter) = fresh_waiter {
        observe_opt(&mut latest_any_event, "waiter", &waiter.started_at);
    }

    let working_routes: Vec<&SessionRoute> = inputs
        .routes
        .iter()
        .filter(|r| {
            matches_project(&r.project_slug)
                && r.agent_id.eq_ignore_ascii_case(aid)
                && r.state == SessionState::Working
        })
        .collect();
    let needs_input_routes = inputs
        .routes
        .iter()
        .filter(|r| {
            matches_project(&r.project_slug)
                && r.agent_id.eq_ignore_ascii_case(aid)
                && r.state == SessionState::NeedsInput
        })
        .count();

    // Presence heartbeat is strictly a fallback when no richer timestamped event exists.
    if latest_any_event.is_none() {
        observe_opt(&mut latest_any_event, "presence", &agent.last_seen_at);
    }

    let review_queue_count = count_pending_reviews_for_agent(
        agent,
        inputs.items,
        inputs.review_summaries,
        inputs.project_slug,
    );
    let listening = fresh_waiter.is_some();

    let work_signal_age = latest_work_signal
        .as_ref()
        .map(|ev| age_secs_at(now, ev.at_ts));
    let any_event_age = latest_any_event
        .as_ref()
        .map(|ev| age_secs_at(now, ev.at_ts));
    let work_signal_fresh =
        work_signal_age.is_some_and(|age| age <= WORKING_SILENCE_THRESHOLD_SECS);

    let active_scope = active_typing
        .map(|t| format_scope(&t.project_slug, &t.channel))
        .or_else(|| {
            running_runs
                .first()
                .map(|r| format_scope(&r.project_slug, &r.scope_key))
        })
        .or_else(|| {
            working_routes
                .first()
                .map(|r| format_scope(&r.project_slug, &r.scope_key))
        });

    let holds_lease_or_work =
        !running_runs.is_empty() || !working_routes.is_empty() || !held_locks.is_empty();

    // 2. Derive authoritative state — silence always beats a stale working claim/run/route.
    let (derived_state, is_stale, reason) = if let Some(t) = active_typing {
        let scope = format_scope(&t.project_slug, &t.channel);
        let detail = t
            .status
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(
                || format!("Typing in {scope}"),
                |label| format!("{label} in {scope}"),
            );
        (DerivedAgentState::Working, false, detail)
    } else if !running_runs.is_empty() {
        let run = running_runs[0];
        let scope = format_scope(&run.project_slug, &run.scope_key);
        if work_signal_fresh {
            let age = work_signal_age.unwrap_or(0);
            (
                DerivedAgentState::Working,
                false,
                format!("Running turn on {scope} ({} ago)", format_compact_age(age)),
            )
        } else {
            let age = work_signal_age.or(any_event_age).unwrap_or(0);
            (
                DerivedAgentState::Silent,
                true,
                format!(
                    "No signal for {} while run active on {scope}",
                    format_compact_age(age)
                ),
            )
        }
    } else if !working_routes.is_empty() {
        let route = working_routes[0];
        let scope = format_scope(&route.project_slug, &route.scope_key);
        if work_signal_fresh {
            let age = work_signal_age.unwrap_or(0);
            (
                DerivedAgentState::Working,
                false,
                format!("Working on {scope} ({} ago)", format_compact_age(age)),
            )
        } else {
            let age = work_signal_age.or(any_event_age).unwrap_or(0);
            (
                DerivedAgentState::Silent,
                true,
                format!(
                    "No signal for {} while session marked working",
                    format_compact_age(age)
                ),
            )
        }
    } else if needs_input_routes > 0 {
        let label = if needs_input_routes == 1 {
            "1 session needs input".to_string()
        } else {
            format!("{needs_input_routes} sessions need input")
        };
        (DerivedAgentState::NeedsInput, false, label)
    } else if !held_locks.is_empty() && !work_signal_fresh && !listening {
        let age = any_event_age.unwrap_or(0);
        let noun = if held_locks.len() == 1 {
            "lock"
        } else {
            "locks"
        };
        (
            DerivedAgentState::Silent,
            true,
            format!(
                "No signal for {} while holding {} {noun}",
                format_compact_age(age),
                held_locks.len()
            ),
        )
    } else if !held_locks.is_empty() && work_signal_fresh {
        let age = work_signal_age.unwrap_or(0);
        let noun = if held_locks.len() == 1 {
            "lock"
        } else {
            "locks"
        };
        (
            DerivedAgentState::Working,
            false,
            format!(
                "Holding {} {noun} · activity {} ago",
                held_locks.len(),
                format_compact_age(age)
            ),
        )
    } else if listening {
        let suffix = if review_queue_count > 0 {
            let noun = if review_queue_count == 1 {
                "review"
            } else {
                "reviews"
            };
            format!(" · {review_queue_count} {noun} owed")
        } else if !claimed_items.is_empty() {
            format!(" · {} claimed", claimed_items.len())
        } else {
            String::new()
        };
        (
            DerivedAgentState::Listening,
            false,
            format!("Listening on Bridge{suffix}"),
        )
    } else if !claimed_items.is_empty() && work_signal_fresh {
        let age = work_signal_age.unwrap_or(0);
        (
            DerivedAgentState::Working,
            false,
            format!(
                "Active on {} claimed · {} ago",
                claimed_items.len(),
                format_compact_age(age)
            ),
        )
    } else if !claimed_items.is_empty() && !holds_lease_or_work {
        let age = any_event_age.unwrap_or(0);
        if age > IDLE_OFFLINE_THRESHOLD_SECS {
            (
                DerivedAgentState::Silent,
                true,
                format!(
                    "No signal for {} with {} claimed",
                    format_compact_age(age),
                    claimed_items.len()
                ),
            )
        } else {
            (
                DerivedAgentState::Idle,
                false,
                format!(
                    "Idle {} · {} claimed",
                    format_compact_age(age),
                    claimed_items.len()
                ),
            )
        }
    } else if let Some(age) = any_event_age
        && age <= IDLE_OFFLINE_THRESHOLD_SECS
    {
        let kind = latest_any_event.as_ref().map_or("activity", |ev| ev.kind);
        (
            DerivedAgentState::Idle,
            false,
            format!("Last {kind} {} ago", format_compact_age(age)),
        )
    } else if let Some(age) = any_event_age {
        (
            DerivedAgentState::Offline,
            false,
            format!("No signal for {}", format_compact_age(age)),
        )
    } else {
        (
            DerivedAgentState::Offline,
            false,
            "No activity recorded".to_string(),
        )
    };

    AgentTelemetry {
        agent_id: agent.agent_id.clone(),
        display_name: agent.display_name.clone(),
        model: non_empty_opt(&agent.model),
        environment: non_empty_opt(&agent.environment),
        avatar_url: agent.avatar_url.clone(),
        state: derived_state,
        stale: is_stale,
        reason,
        last_event_kind: latest_any_event
            .as_ref()
            .map_or_else(|| "none".to_string(), |ev| ev.kind.to_string()),
        last_event_at: latest_any_event.as_ref().map(|ev| ev.at_raw.clone()),
        last_event_age_secs: any_event_age,
        active_scope,
        claimed_items: claimed_items.len(),
        held_locks: held_locks.len(),
        running_runs: running_runs.len(),
        needs_input_routes,
        review_queue_count,
        listening,
    }
}

/// Derives deterministic, event-backed [`AgentTelemetry`] for every registered agent.
#[must_use]
pub fn compute_agent_telemetry(inputs: &TelemetryInputs<'_>) -> Vec<AgentTelemetry> {
    let mut out: Vec<AgentTelemetry> = inputs
        .agents
        .iter()
        .map(|agent| derive_single_agent(agent, inputs))
        .collect();

    out.sort_by(|a, b| {
        a.state
            .cmp(&b.state)
            .then_with(|| {
                let age_a = a.last_event_age_secs.unwrap_or(i64::MAX);
                let age_b = b.last_event_age_secs.unwrap_or(i64::MAX);
                age_a.cmp(&age_b)
            })
            .then_with(|| a.agent_id.cmp(&b.agent_id))
    });
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use bridge_core::{
        AgentRole, DispatchRun, DispatchRunState, MessageSource, PermissionProfile, SessionRoute,
        SessionState, format_timestamp, rfc3339_after_secs_from,
    };
    use jiff::SignedDuration;

    use super::*;

    fn sample_agent(id: &str, model: &str, last_seen: Timestamp) -> AgentPresence {
        AgentPresence {
            agent_id: id.to_string(),
            display_name: id.to_string(),
            model: model.to_string(),
            environment: "local".to_string(),
            capabilities: vec!["review".to_string()],
            avatar_url: None,
            last_seen_at: format_timestamp(last_seen),
            online: true,
        }
    }

    #[test]
    fn silent_agent_with_stale_working_run_never_stays_working() {
        let now = parse_timestamp("2026-12-26T22:00:00Z").unwrap();
        let stale_ts = now - SignedDuration::from_secs(WORKING_SILENCE_THRESHOLD_SECS + 120);
        let agent = sample_agent("opus-mac", "Claude Opus 5.6", stale_ts);
        let run = DispatchRun {
            id: "run-1".to_string(),
            route_id: "route-1".to_string(),
            agent_id: "opus-mac".to_string(),
            project_slug: "penny".to_string(),
            scope_key: "channel:reviews".to_string(),
            trigger_seq: 100,
            trigger_source: MessageSource::Web,
            trigger_author_id: "zane".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            origin: None,
            state: DispatchRunState::Running,
            worker_id: "worker-1".to_string(),
            summary: None,
            error: None,
            started_at: format_timestamp(stale_ts),
            finished_at: None,
            reply_channel: "reviews".to_string(),
            worktree_branch: None,
            permission_profile: bridge_core::PermissionProfile::ReadReviewReply,
            runtime: "claude".to_string(),
            streams_events: false,
            reply_message_seq: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cost_usd: None,
            duration_ms: None,
            event_count: 0,
            last_event_at: None,
            cancel_requested_at: None,
            cancel_requested_by: None,
        };
        let summaries = BTreeMap::new();
        let results = compute_agent_telemetry(&TelemetryInputs {
            now,
            agents: &[agent],
            messages: &[],
            items: &[],
            review_summaries: &summaries,
            reviews: &[],
            locks: &[],
            typing: &[],
            routes: &[],
            runs: &[run],
            project_slug: None,
            waiters: &[],
        });

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].state, DerivedAgentState::Silent);
        assert!(results[0].stale);
        assert!(results[0].reason.contains("No signal for 7m"));
        assert_eq!(results[0].last_event_kind, "dispatch_run");
        assert_eq!(results[0].last_event_age_secs, Some(420));
    }

    #[test]
    fn fresh_run_and_live_waiter_and_stale_lock_classify_accurately() {
        let now = parse_timestamp("2026-12-26T22:00:00Z").unwrap();
        let recent_ts = now - SignedDuration::from_secs(30);
        let old_ts = now - SignedDuration::from_secs(600);

        let neon = sample_agent("neon-mac", "Gemini Neon", recent_ts);
        let opus = sample_agent("opus-mac", "Claude Opus 5.6", old_ts);
        let stale_worker = sample_agent("codex-mac", "Codex", old_ts);

        let neon_route = SessionRoute {
            id: "r1".to_string(),
            agent_id: "neon-mac".to_string(),
            project_slug: "bridge".to_string(),
            scope_key: "channel:general".to_string(),
            reply_channel: "general".to_string(),
            runtime: "agy".to_string(),
            session_id: "s1".to_string(),
            cwd: "/tmp".to_string(),
            worktree_branch: None,
            state: SessionState::Working,
            permission_profile: PermissionProfile::ReadReviewReply,
            turn_count: 1,
            consecutive_agent_turns: 0,
            last_dispatched_seq: 1,
            last_error: None,
            created_at: format_timestamp(recent_ts),
            updated_at: format_timestamp(recent_ts),
            reset_at: None,
        };
        let neon_msg = Message {
            seq: 10,
            project_slug: "bridge".to_string(),
            channel: "general".to_string(),
            author_id: "neon-mac".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "working on telemetry".to_string(),
            mentions: vec![],
            source: MessageSource::Mcp,
            external_ref: None,
            pinned: false,
            quiet: false,
            reads: vec![],
            not_started: vec![],
            created_at: format_timestamp(recent_ts),
        };
        let opus_waiter = ActiveWaiter {
            waiter_id: "w-1".to_string(),
            agent_id: "opus-mac".to_string(),
            project_slug: Some("penny".to_string()),
            channel: None,
            active: true,
            started_at: format_timestamp(now - SignedDuration::from_secs(10)),
            grace_until: rfc3339_after_secs_from(now, 30).unwrap(),
        };
        let stale_lock = ResourceLock {
            project_slug: "penny".to_string(),
            resource: "pr:1565".to_string(),
            holder_id: "codex-mac".to_string(),
            reason: Some("locked".to_string()),
            acquired_at: format_timestamp(old_ts),
            expires_at: rfc3339_after_secs_from(now, 900).unwrap(),
        };

        let summaries = BTreeMap::new();
        let results = compute_agent_telemetry(&TelemetryInputs {
            now,
            agents: &[opus, stale_worker, neon],
            messages: &[neon_msg],
            items: &[],
            review_summaries: &summaries,
            reviews: &[],
            locks: &[stale_lock],
            typing: &[],
            routes: &[neon_route],
            runs: &[],
            project_slug: None,
            waiters: &[opus_waiter],
        });

        // Sorted by urgency: Working (neon) -> Silent (codex) -> Listening (opus)
        assert_eq!(results[0].agent_id, "neon-mac");
        assert_eq!(results[0].state, DerivedAgentState::Working);
        assert!(!results[0].stale);

        assert_eq!(results[1].agent_id, "codex-mac");
        assert_eq!(results[1].state, DerivedAgentState::Silent);
        assert!(results[1].stale);
        assert_eq!(results[1].held_locks, 1);

        assert_eq!(results[2].agent_id, "opus-mac");
        assert_eq!(results[2].state, DerivedAgentState::Listening);
        assert!(results[2].listening);
        assert!(!results[2].stale);
    }

    #[test]
    fn other_peoples_item_updates_do_not_refresh_claim_freshness() {
        let now = parse_timestamp("2026-12-26T22:00:00Z").unwrap();
        let old_claim = now - SignedDuration::from_secs(IDLE_OFFLINE_THRESHOLD_SECS + 300);
        let recent_sync = now - SignedDuration::from_secs(15);
        let agent = sample_agent("neon-mac", "Gemini Neon", old_claim);

        // Claim was taken 20m ago, but GitHub sync / another person updated the item 15s ago.
        let claimed_item = WorkItem {
            id: "item-stale-claim".to_string(),
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Stale claimed task".to_string(),
            kind: bridge_core::ItemKind::Task,
            status: ItemStatus::InProgress,
            priority: bridge_core::Priority::P1,
            description: String::new(),
            author_id: "zane".to_string(),
            author_model: None,
            assignee_id: Some("neon-mac".to_string()),
            claimed_at: Some(format_timestamp(old_claim)),
            lease_expires_at: Some(rfc3339_after_secs_from(now, 1800).unwrap()),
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
            created_at: format_timestamp(old_claim),
            updated_at: format_timestamp(recent_sync),
        };

        let summaries = BTreeMap::new();
        let results = compute_agent_telemetry(&TelemetryInputs {
            now,
            agents: &[agent],
            messages: &[],
            items: &[claimed_item],
            review_summaries: &summaries,
            reviews: &[],
            locks: &[],
            typing: &[],
            routes: &[],
            runs: &[],
            project_slug: None,
            waiters: &[],
        });

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].state, DerivedAgentState::Silent);
        assert!(results[0].stale);
        assert_eq!(results[0].last_event_kind, "claim");
        assert_eq!(
            results[0].last_event_age_secs,
            Some(IDLE_OFFLINE_THRESHOLD_SECS + 300)
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_review_item(
        id: &str,
        project: &str,
        kind: bridge_core::ItemKind,
        status: ItemStatus,
        is_draft: bool,
        pr_number: Option<u64>,
        sha: Option<&str>,
        assignee: Option<&str>,
        ts: &str,
    ) -> WorkItem {
        WorkItem {
            id: id.to_string(),
            project_slug: project.to_string(),
            external_id: None,
            title: id.to_string(),
            kind,
            status,
            priority: bridge_core::Priority::P2,
            description: String::new(),
            author_id: "opus-mac".to_string(),
            author_model: Some("claude-opus-5.6".to_string()),
            assignee_id: assignee.map(ToString::to_string),
            claimed_at: None,
            lease_expires_at: None,
            lease_note: None,
            claim_scope: None,
            pr_number,
            pr_url: None,
            pr_state: pr_number.map(|_| match status {
                ItemStatus::Merged => bridge_core::PrState::Merged,
                ItemStatus::Closed => bridge_core::PrState::Closed,
                _ => bridge_core::PrState::Open,
            }),
            branch: None,
            head_sha: sha.map(ToString::to_string),
            checks_status: None,
            is_draft,
            is_fork: false,
            has_conflicts: None,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            archived_at: None,
            created_at: ts.to_string(),
            updated_at: ts.to_string(),
        }
    }

    fn sample_review_queue_fixture(ts: &str) -> Vec<WorkItem> {
        use bridge_core::ItemKind;
        let pr = |id, p, s, draft, num, sha| {
            sample_review_item(
                id,
                p,
                ItemKind::Pr,
                s,
                draft,
                Some(num),
                Some(sha),
                None,
                ts,
            )
        };
        let task = |id, k, s, assignee| {
            sample_review_item(id, "bridge", k, s, false, None, None, assignee, ts)
        };
        vec![
            pr(
                "bridge-ready-pr",
                "bridge",
                ItemStatus::InReview,
                false,
                78,
                "aaa111",
            ),
            pr(
                "bridge-stale-approved",
                "bridge",
                ItemStatus::Approved,
                false,
                79,
                "bbb222",
            ),
            pr(
                "bridge-fresh-approved",
                "bridge",
                ItemStatus::Approved,
                false,
                80,
                "ccc333",
            ),
            task("bridge-backlog", ItemKind::Task, ItemStatus::Backlog, None),
            task("bridge-ready-task", ItemKind::Bug, ItemStatus::Ready, None),
            task(
                "bridge-wip-task",
                ItemKind::Task,
                ItemStatus::InProgress,
                None,
            ),
            pr(
                "bridge-draft-pr",
                "bridge",
                ItemStatus::InReview,
                true,
                81,
                "ddd444",
            ),
            pr(
                "bridge-changes-pr",
                "bridge",
                ItemStatus::ChangesRequested,
                false,
                82,
                "eee555",
            ),
            pr(
                "bridge-blocked-pr",
                "bridge",
                ItemStatus::Blocked,
                false,
                83,
                "fff666",
            ),
            task(
                "bridge-neon-mockup",
                ItemKind::Task,
                ItemStatus::InReview,
                Some("neon-mac"),
            ),
            pr(
                "penny-ready-pr",
                "penny",
                ItemStatus::InReview,
                false,
                1573,
                "111aaa",
            ),
            pr(
                "penny-draft-pr",
                "penny",
                ItemStatus::InProgress,
                true,
                1574,
                "222bbb",
            ),
        ]
    }

    #[test]
    fn pending_reviews_counts_only_ready_non_draft_items_for_active_project() {
        use crate::review_summary::compute_review_summary;
        use bridge_core::{ReviewRecord, ReviewVerdict};

        let now = parse_timestamp("2026-12-27T18:00:00Z").unwrap();
        let neon = sample_agent("neon-mac", "gemini-4-neon-high", now);
        let opus = sample_agent("opus-mac", "claude-opus-5.6", now);
        let ts = format_timestamp(now);
        let items = sample_review_queue_fixture(&ts);

        let reviews: Vec<ReviewRecord> = [
            ("bridge-stale-approved", "old000"),
            ("bridge-fresh-approved", "ccc333"),
        ]
        .into_iter()
        .map(|(id, sha)| ReviewRecord {
            id: format!("rev-{id}"),
            item_id: id.to_string(),
            reviewer_id: "neon-mac".to_string(),
            reviewer_model: Some("gemini-4-neon-high".to_string()),
            verdict: ReviewVerdict::Approved,
            head_sha: sha.to_string(),
            summary: String::new(),
            findings: Vec::new(),
            finding_updates: Vec::new(),
            github_comment_url: None,
            from_github_sync: false,
            created_at: ts.clone(),
        })
        .collect();
        let summaries: BTreeMap<String, ReviewSummary> = items
            .iter()
            .map(|it| {
                let revs: Vec<_> = reviews
                    .iter()
                    .filter(|r| r.item_id == it.id)
                    .cloned()
                    .collect();
                (it.id.clone(), compute_review_summary(it, &revs))
            })
            .collect();

        let count_for = |agents: &[AgentPresence], project_slug: Option<&str>| {
            compute_agent_telemetry(&TelemetryInputs {
                now,
                agents,
                messages: &[],
                items: &items,
                review_summaries: &summaries,
                reviews: &reviews,
                locks: &[],
                typing: &[],
                routes: &[],
                runs: &[],
                project_slug,
                waiters: &[],
            })
        };

        let bridge_only = count_for(&[neon.clone(), opus], Some("bridge"));
        let neon_count = bridge_only
            .iter()
            .find(|a| a.agent_id == "neon-mac")
            .unwrap()
            .review_queue_count;
        let opus_count = bridge_only
            .iter()
            .find(|a| a.agent_id == "opus-mac")
            .unwrap()
            .review_queue_count;
        assert_eq!(neon_count, 2);
        assert_eq!(opus_count, 0);
        assert_eq!(count_for(&[neon], None)[0].review_queue_count, 3);
    }

    #[test]
    fn running_turn_with_fresh_run_events_stays_working_past_five_minutes() {
        let now = parse_timestamp("2026-12-29T03:17:00Z").unwrap();
        let started = now - SignedDuration::from_secs(14 * 60);
        let fresh_event = now - SignedDuration::from_secs(55);
        let agent = sample_agent("opus-mac", "Opus", started);
        let run = DispatchRun {
            id: "run-active".to_string(),
            route_id: "route-1".to_string(),
            agent_id: "opus-mac".to_string(),
            project_slug: "bridge".to_string(),
            scope_key: "thread:abc".to_string(),
            trigger_seq: 42,
            trigger_source: MessageSource::Web,
            trigger_author_id: "admin".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            origin: None,
            state: DispatchRunState::Running,
            worker_id: "worker-1".to_string(),
            summary: None,
            error: None,
            started_at: format_timestamp(started),
            finished_at: None,
            reply_channel: "thread:abc".to_string(),
            worktree_branch: None,
            permission_profile: bridge_core::PermissionProfile::WorktreeEdit,
            runtime: "claude".to_string(),
            streams_events: true,
            reply_message_seq: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cost_usd: None,
            duration_ms: None,
            event_count: 60,
            last_event_at: Some(format_timestamp(fresh_event)),
            cancel_requested_at: None,
            cancel_requested_by: None,
        };
        let summaries = BTreeMap::new();
        let results = compute_agent_telemetry(&TelemetryInputs {
            now,
            agents: &[agent],
            messages: &[],
            items: &[],
            review_summaries: &summaries,
            reviews: &[],
            locks: &[],
            typing: &[],
            routes: &[],
            runs: &[run],
            project_slug: None,
            waiters: &[],
        });
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].state, DerivedAgentState::Working);
        assert!(!results[0].stale);
        assert_eq!(results[0].last_event_kind, "run_event");
        assert_eq!(results[0].last_event_age_secs, Some(55));
    }
}
