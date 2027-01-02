//! Pure, deterministic routing, provenance gating, PR-scope extraction, waiter stand-down,
//! bounce-cap enforcement, and session rotation policy.

pub use bridge_core::extract_pr_numbers;

use bridge_core::{
    AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX, AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, ActiveWaiter,
    AgentRole, GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX, GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX,
    GOAL_PLAN_EXTERNAL_REF_PREFIX, GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX,
    GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX, GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX, Message,
    MessageSource, ModelSelection, ORCH_STEER_EXTERNAL_REF_PREFIX, PermissionProfile,
    ProjectDispatchSettings, SENDTO_EXTERNAL_REF_PREFIX, SUBAGENT_CHANNEL_PREFIX,
    SUBAGENT_READ_EXTERNAL_REF_PREFIX, SUBAGENT_WORK_EXTERNAL_REF_PREFIX, SYSTEM_AUTHOR_ID,
    SessionRoute, SkillMode, ThreadWakeMode, TurnPhase, WAKEUP_EXTERNAL_REF_PREFIX,
    WORK_QUEUE_EXTERNAL_REF_PREFIX, is_expired,
};
use jiff::Timestamp;

use crate::config::AgentDispatchConfig;

/// Deterministic session scope derived from a message's channel and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedScope {
    /// Persistent routing key (`thread:<id>`, `item:<id>`, `subagent:<id>`, `pr:<num>`, or
    /// `channel:<name>`).
    pub scope_key: String,
    /// Channel where replies must be posted back.
    pub reply_channel: String,
}

/// Result of evaluating whether a message should trigger a dispatched turn for an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerDecision {
    /// Message passed provenance, targeting, and allow-list gates and should be routed.
    Dispatch {
        /// Deterministic session scope and reply channel.
        scope: ResolvedScope,
        /// `true` when triggered by a verified human (`Admin`), resetting agent bounce counters.
        human_triggered: bool,
    },
    /// Message was cleanly ignored with a structured reason for audit logs.
    Skip(SkipReason),
}

/// Structured reason why a message was not dispatched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Trigger came from an untrusted transport (e.g. `discord`, `github`, `system`).
    UntrustedSource,
    /// Trigger lacked a verified `Admin` or `Agent` author role.
    UntrustedAuthorRole,
    /// Message was authored by the target agent itself (self-trigger guard).
    SelfAuthored,
    /// Target project is not allow-listed for this agent.
    ProjectNotAllowed,
    /// Message did not explicitly `@mention` this agent, its display name, or `@all`.
    NotAddressed,
}

/// Route-level execution policy evaluation (bounce cap + turn/idle rotation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutePolicyDecision {
    /// Proceed with the turn; `force_rotate` indicates whether to start a fresh CLI session ID.
    Proceed {
        /// Whether to rotate the underlying CLI conversation before executing this turn.
        force_rotate: bool,
    },
    /// Stop dispatching because consecutive agent-to-agent turns reached `max_agent_bounces`.
    BounceCapReached,
}

/// Returns `true` strictly when the message arrived via an authenticated Bridge transport
/// (`web`, `mcp`, or `dispatched`) from a verified `Admin` or `Agent` identity.
///
/// Messages mirrored from `discord`, `github`, or `system` NEVER pass this gate.
#[must_use]
pub const fn is_trusted_source(source: MessageSource) -> bool {
    matches!(
        source,
        MessageSource::Web | MessageSource::Mcp | MessageSource::Dispatched
    )
}

/// Returns `true` strictly when the author role is a verified `Admin` or `Agent`.
#[must_use]
pub const fn is_trusted_role(role: Option<AgentRole>) -> bool {
    matches!(role, Some(AgentRole::Admin | AgentRole::Agent))
}

/// Returns `true` when `body` begins with an explicit read-only mode directive
/// (`[mode: discuss]` or `[mode: plan]`, case-insensitive) set by the composer mode toggle.
#[must_use]
pub fn message_requests_read_only_mode(body: &str) -> bool {
    let trimmed = body.trim_start();
    trimmed
        .get(..15)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("[mode: discuss]"))
        || trimmed
            .get(..12)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("[mode: plan]"))
}

fn explicit_composer_phase(body: &str) -> Option<TurnPhase> {
    let trimmed = body.trim_start();
    if trimmed
        .get(..12)
        .is_some_and(|p| p.eq_ignore_ascii_case("[mode: plan]"))
    {
        return Some(TurnPhase::Plan);
    }
    if trimmed
        .get(..13)
        .is_some_and(|p| p.eq_ignore_ascii_case("[mode: build]"))
    {
        return Some(TurnPhase::Implement);
    }
    if trimmed
        .get(..15)
        .is_some_and(|p| p.eq_ignore_ascii_case("[mode: discuss]"))
    {
        return Some(TurnPhase::Default);
    }
    None
}

fn body_looks_like_review_request(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "re-review",
        "rereview",
        "cross-review",
        "cross-model review",
        "review pr",
        "review #",
        "ready for review",
        "please review",
        "can you review",
        "could you review",
        "needs review",
        "review this pr",
        "review the pr",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn body_looks_like_plan_request(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "draft a plan",
        "propose a plan",
        "outline a plan",
        "write a plan",
        "create a plan",
        "write an rfc",
        "draft an rfc",
        "design plan",
        "implementation plan",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Classifies a single dispatched turn into a [`TurnPhase`] (`plan`, `implement`, `review`, or
/// `default`) for per-project model & effort selection.
///
/// Priority order:
/// 1. Explicit composer directive (`[mode: plan]`, `[mode: build]`, `[mode: discuss]`).
/// 2. Subagent scopes (`subagent:<id>`): `WorktreeEdit` -> `Implement`, `ReadReviewReply` -> `Review`.
/// 3. Hub-generated goal wakeups (`goal-plan:` / `goal-meeting-discuss:` / `goal-unblock:` ->
///    `Plan`; `goal-meeting-commit:` / `goal-step-feedback:` / `goal-step-check:` -> `Implement`).
/// 4. Hub-generated work wakeups in `worktree_edit` (except `:vpass:`) -> `Implement`.
/// 5. Review scope/channel (`#reviews`, `pr:*`) or explicit review/re-review request phrase.
/// 6. Lead triage or explicit planning thread/request (`rfcs` / `architecture` when read-only).
/// 7. Worktree editing turn (`PermissionProfile::WorktreeEdit`) -> `Implement`.
/// 8. Otherwise `Default`.
#[must_use]
pub fn resolve_turn_phase(
    trigger_message: &Message,
    scope: &ResolvedScope,
    turn_profile: PermissionProfile,
    thread_category: Option<&str>,
    is_lead_triage: bool,
) -> TurnPhase {
    if let Some(explicit) = explicit_composer_phase(&trigger_message.body) {
        return explicit;
    }

    if scope.scope_key.starts_with(SUBAGENT_CHANNEL_PREFIX) {
        return match turn_profile {
            PermissionProfile::WorktreeEdit => TurnPhase::Implement,
            PermissionProfile::ReadReviewReply => TurnPhase::Review,
        };
    }

    if let Some(goal_phase) = goal_system_turn_phase(trigger_message) {
        return goal_phase;
    }

    // Hub-generated work wakeups (`changes_requested`, `verification_failed`, `checks_failed`
    // (`:cfail:`), `checks_passed` (`:cpass:`), `:ready-merge:`, conflict and blocker-unblocked
    // wakeups) executing in `worktree_edit` are always implementation turns even when posted in
    // `#reviews`, scoped to `pr:<num>`, or when an untrusted PR title/body mentions "review".
    // Verified-PR (`:vpass:`), green-CI review (`:needs-review:`), and awaiting-review stall
    // wakeups keep `TurnPhase::Review` so opposite-model reviewers use the review phase while
    // still having `worktree_edit` access to call `bridge_review_submit`.
    if is_autopilot_work_event(trigger_message, "needs-review")
        || is_stall_review_wakeup(trigger_message)
    {
        return TurnPhase::Review;
    }
    if is_bridge_system_work_wakeup(trigger_message)
        && !is_autopilot_work_event(trigger_message, "vpass")
        && matches!(turn_profile, PermissionProfile::WorktreeEdit)
    {
        return TurnPhase::Implement;
    }

    let ch_lower = trigger_message.channel.trim().to_ascii_lowercase();
    if ch_lower == "reviews"
        || scope.scope_key.starts_with("pr:")
        || body_looks_like_review_request(&trigger_message.body)
    {
        return TurnPhase::Review;
    }

    if is_lead_triage {
        return TurnPhase::Plan;
    }

    if matches!(turn_profile, PermissionProfile::WorktreeEdit) {
        return TurnPhase::Implement;
    }

    if let Some(cat) = thread_category.map(str::trim)
        && (cat.eq_ignore_ascii_case("rfcs")
            || cat.eq_ignore_ascii_case("rfc")
            || cat.eq_ignore_ascii_case("architecture"))
    {
        return TurnPhase::Plan;
    }

    if body_looks_like_plan_request(&trigger_message.body) {
        return TurnPhase::Plan;
    }

    TurnPhase::Default
}

/// Maps a resolved [`TurnPhase`] (from [`resolve_turn_phase`]) to a [`SkillMode`] so skill
/// injection and per-phase model selection share one authoritative turn classifier.
///
/// Only hub-authored [`MessageSource::System`] messages carrying the hub-controlled
/// [`AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX`] (`"autopilot-health:"`) map to
/// [`SkillMode::HealthCheck`]; untrusted body text (such as a PR title containing
/// `"health check"`) can never hijack review or build skill selection.
#[must_use]
pub fn skill_mode_for_turn_phase(
    turn_phase: TurnPhase,
    turn_profile: PermissionProfile,
    trigger_message: &Message,
) -> SkillMode {
    if is_bridge_system_message(trigger_message)
        && trigger_message
            .external_ref
            .as_deref()
            .is_some_and(|r| r.starts_with(AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX))
    {
        return SkillMode::HealthCheck;
    }

    match turn_phase {
        TurnPhase::Plan => SkillMode::Plan,
        TurnPhase::Implement => SkillMode::Build,
        TurnPhase::Review => SkillMode::Review,
        TurnPhase::Default => match turn_profile {
            PermissionProfile::WorktreeEdit => SkillMode::Build,
            PermissionProfile::ReadReviewReply => SkillMode::Plan,
        },
    }
}

/// Classifies a turn's [`SkillMode`] by delegating to [`resolve_turn_phase`] and
/// [`skill_mode_for_turn_phase`] (keeping skills aligned with per-phase model routing).
#[must_use]
pub fn infer_turn_skill_mode(
    trigger_message: &Message,
    scope: &ResolvedScope,
    turn_profile: PermissionProfile,
    thread_category: Option<&str>,
    is_lead_triage: bool,
) -> SkillMode {
    let phase = resolve_turn_phase(
        trigger_message,
        scope,
        turn_profile,
        thread_category,
        is_lead_triage,
    );
    skill_mode_for_turn_phase(phase, turn_profile, trigger_message)
}

/// Resolves the effective `(model, effort)` for a turn by layering the project's per-agent,
/// per-phase override on top of the agent's baseline `dispatch.toml` model.
#[must_use]
pub fn resolve_turn_model_selection(
    agent_id: &str,
    phase: TurnPhase,
    project_settings: Option<&ProjectDispatchSettings>,
    fallback_model: Option<&str>,
) -> (Option<String>, Option<String>) {
    let key = agent_id.trim().to_ascii_lowercase();
    if let Some(sel) = project_settings
        .and_then(|ps| ps.model_overrides.as_ref())
        .and_then(|map| map.get(&key))
        .and_then(|overrides| overrides.resolve_for_phase(phase))
    {
        return (Some(sel.model.clone()), sel.effort.clone());
    }
    let fallback = fallback_model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(ToString::to_string);
    let _ = ModelSelection::default();
    (fallback, None)
}

/// Resolves the effective [`PermissionProfile`] for a single dispatched turn on a project.
///
/// Escalation to [`PermissionProfile::WorktreeEdit`] requires:
/// 1. Explicit opt-in in local `dispatch.toml` (`configured == WorktreeEdit`)
/// 2. Runtime driver support (`driver_max == WorktreeEdit`)
/// 3. Trusted internal Bridge trigger:
///    - Verified human `Admin` over `Web | Mcp` (always permitted), OR
///    - When `allow_agent_worktree_edit` is `true` for the project: verified `Agent` over
///      `Web | Mcp | Dispatched` (uniform thread/item sessions for peer handoffs & reviews)
///
/// Untrusted external transports (`Discord`, `GitHub`, `System`) and non-`Admin`/`Agent` roles
/// NEVER escalate to `WorktreeEdit`.
#[must_use]
pub const fn resolve_turn_permission_profile_for_project(
    configured: PermissionProfile,
    driver_max: PermissionProfile,
    human_triggered: bool,
    trigger_source: MessageSource,
    trigger_author_role: Option<AgentRole>,
    allow_agent_worktree_edit: bool,
) -> PermissionProfile {
    if !matches!(configured, PermissionProfile::WorktreeEdit)
        || !matches!(driver_max, PermissionProfile::WorktreeEdit)
    {
        return PermissionProfile::ReadReviewReply;
    }

    let direct_admin_trigger = human_triggered
        && matches!(trigger_author_role, Some(AgentRole::Admin))
        && matches!(trigger_source, MessageSource::Web | MessageSource::Mcp);
    let trusted_agent_trigger = allow_agent_worktree_edit
        && matches!(trigger_author_role, Some(AgentRole::Agent))
        && matches!(
            trigger_source,
            MessageSource::Web | MessageSource::Mcp | MessageSource::Dispatched
        );

    if direct_admin_trigger || trusted_agent_trigger {
        PermissionProfile::WorktreeEdit
    } else {
        PermissionProfile::ReadReviewReply
    }
}

/// Resolves the effective [`PermissionProfile`] for a single dispatched turn (strict admin-only
/// escalation; use [`resolve_turn_permission_profile_for_project`] when a project opts into
/// uniform agent `worktree_edit` thread sessions).
#[must_use]
pub const fn resolve_turn_permission_profile(
    configured: PermissionProfile,
    driver_max: PermissionProfile,
    human_triggered: bool,
    trigger_source: MessageSource,
    trigger_author_role: Option<AgentRole>,
) -> PermissionProfile {
    resolve_turn_permission_profile_for_project(
        configured,
        driver_max,
        human_triggered,
        trigger_source,
        trigger_author_role,
        false,
    )
}

/// Resolves the effective [`PermissionProfile`] for a specific triggering [`Message`] on a
/// project.
///
/// Extends [`resolve_turn_permission_profile_for_project`] so:
/// - Hub-generated authorized orchestrator steers ([`is_bridge_system_orch_steer`]: `orch-steer:`)
///   preserve [`PermissionProfile::WorktreeEdit`] whenever the agent and driver support it (even
///   when `allow_agent_worktree_edit = false`, because the Hub already verified human-origin owner
///   authority).
/// - Other hub-generated work wakeups ([`is_bridge_system_work_wakeup`]: authenticated Bridge
///   `changes_requested` reviews, hub-executed `verification_failed` / `verification_passed` runs,
///   CI `checks_failed` (`:cfail:`), `checks_passed` (`:cpass:`), and `:ready-merge:` wakeups,
///   blocker-unblocked and conflict `wakeup:` notifications, `work-queue:` handouts,
///   `subagent-work:` kickoffs, and goal execution wakeups `goal-plan:`, `goal-meeting-commit:`,
///   `goal-step-feedback:`, `goal-step-check:`, and `goal-unblock:`) escalate to
///   [`PermissionProfile::WorktreeEdit`] when the agent, driver, and project
///   (`allow_agent_worktree_edit = true`) all opt in.
/// - Read-only review wakeups (`autopilot:` / `PrHeadUpdated`), read-only subagent kickoffs
///   (`subagent-read:`), scheduled health checks (`autopilot-health:`), goal check-ins
///   (`goal-checkin:`), goal meeting discussion turns (`goal-meeting-discuss:`), GitHub-synced
///   reviews, and all other `System` messages stay strictly [`PermissionProfile::ReadReviewReply`].
#[must_use]
pub fn resolve_turn_permission_profile_for_message(
    configured: PermissionProfile,
    driver_max: PermissionProfile,
    human_triggered: bool,
    msg: &Message,
    allow_agent_worktree_edit: bool,
) -> PermissionProfile {
    if !matches!(configured, PermissionProfile::WorktreeEdit)
        || !matches!(driver_max, PermissionProfile::WorktreeEdit)
    {
        return PermissionProfile::ReadReviewReply;
    }
    if is_bridge_system_subagent_read_wakeup(msg) {
        return PermissionProfile::ReadReviewReply;
    }
    if is_bridge_system_orch_steer(msg) {
        return PermissionProfile::WorktreeEdit;
    }
    if allow_agent_worktree_edit && is_bridge_system_work_wakeup(msg) {
        return PermissionProfile::WorktreeEdit;
    }
    resolve_turn_permission_profile_for_project(
        configured,
        driver_max,
        human_triggered,
        msg.source,
        msg.author_role,
        allow_agent_worktree_edit,
    )
}

/// Returns `true` for hub-generated system messages (e.g. blocker/autopilot/subagent wakeups):
/// `System` source, authored by the reserved `bridge` handle with role `Agent`. REST and MCP
/// reject clients posting as `System` or `bridge`, so only the hub can produce these. They may
/// trigger a dispatch; only hub work wakeups ([`is_bridge_system_work_wakeup`]) may escalate to
/// `WorktreeEdit` when the project enables `allow_agent_worktree_edit`, and all other `System`
/// messages resolve to `ReadReviewReply`.
#[must_use]
pub fn is_bridge_system_message(msg: &Message) -> bool {
    msg.source == MessageSource::System
        && msg.author_id.trim().eq_ignore_ascii_case(SYSTEM_AUTHOR_ID)
        && msg.author_role == Some(AgentRole::Agent)
}

/// Returns `true` strictly for hub-generated read-only subagent kickoff messages
/// (`subagent-read:...`), which must always stay [`PermissionProfile::ReadReviewReply`].
#[must_use]
pub fn is_bridge_system_subagent_read_wakeup(msg: &Message) -> bool {
    is_bridge_system_message(msg)
        && msg.external_ref.as_deref().is_some_and(|raw| {
            raw.trim_start()
                .starts_with(SUBAGENT_READ_EXTERNAL_REF_PREFIX)
        })
}

/// Returns `true` strictly for hub-generated authorized orchestrator steer messages
/// (`orch-steer:...`), which carry human-origin owner authority verified by the Hub and therefore
/// preserve `worktree_edit` and bypass agent bounce caps.
#[must_use]
pub fn is_bridge_system_orch_steer(msg: &Message) -> bool {
    is_bridge_system_message(msg)
        && msg
            .external_ref
            .as_deref()
            .is_some_and(|raw| raw.trim_start().starts_with(ORCH_STEER_EXTERNAL_REF_PREFIX))
}

/// Returns `true` strictly for hub-generated system **work** wakeups whose reserved
/// `external_ref` prefix authorizes `worktree_edit`:
/// - `autopilot-work:...` (internal `changes_requested`, `verification_failed`,
///   `verification_passed`, `checks_failed`/`:cfail:`, `checks_passed`/`:cpass:`, and
///   `:ready-merge:` autopilot wakeups)
/// - `wakeup:...` (in-transaction blocker-unblocked and `wakeup:conflicts:` task wakeups)
/// - `work-queue:...` (tasks the hub hands out during a shift the owner started)
/// - `subagent-work:...` (isolated-worktree subagent tasks spawned by an authorized orchestrator)
/// - `orch-steer:...` (authorized human-origin orchestrator steer messages)
/// - `goal-plan:...` (hub-posted autonomous goal planning wakeups)
/// - `goal-meeting-commit:...` (Scribe Commit turn executing an agreed goal meeting plan)
/// - `goal-step-feedback:...` (human iteration feedback on a qualitative checklist step)
/// - `goal-step-check:...` (hub-posted qualitative checklist step verification wakeups on PR merge)
/// - `goal-unblock:...` (hub-posted goal unblock huddle wakeups)
#[must_use]
pub fn is_bridge_system_work_wakeup(msg: &Message) -> bool {
    is_bridge_system_message(msg)
        && msg.external_ref.as_deref().is_some_and(|raw| {
            let trimmed = raw.trim_start();
            trimmed.starts_with(AUTOPILOT_WORK_EXTERNAL_REF_PREFIX)
                || trimmed.starts_with(WAKEUP_EXTERNAL_REF_PREFIX)
                || trimmed.starts_with(WORK_QUEUE_EXTERNAL_REF_PREFIX)
                || trimmed.starts_with(SUBAGENT_WORK_EXTERNAL_REF_PREFIX)
                || trimmed.starts_with(ORCH_STEER_EXTERNAL_REF_PREFIX)
                || trimmed.starts_with(GOAL_PLAN_EXTERNAL_REF_PREFIX)
                || trimmed.starts_with(GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX)
                || trimmed.starts_with(GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX)
                || trimmed.starts_with(GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX)
                || trimmed.starts_with(GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX)
        })
}

/// Maps hub-authored autonomous goal wakeup prefixes to their explicit [`TurnPhase`].
fn goal_system_turn_phase(msg: &Message) -> Option<TurnPhase> {
    if !is_bridge_system_message(msg) {
        return None;
    }
    let trimmed = msg.external_ref.as_deref()?.trim_start();
    if trimmed.starts_with(GOAL_PLAN_EXTERNAL_REF_PREFIX)
        || trimmed.starts_with(GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX)
        || trimmed.starts_with(GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX)
    {
        return Some(TurnPhase::Plan);
    }
    if trimmed.starts_with(GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX)
        || trimmed.starts_with(GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX)
        || trimmed.starts_with(GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX)
    {
        return Some(TurnPhase::Implement);
    }
    None
}

/// Returns `true` when `msg` is a hub-generated `autopilot-work:` wakeup whose event segment
/// (`autopilot-work:<rule>:<event>:...`) equals `event`.
fn is_autopilot_work_event(msg: &Message, event: &str) -> bool {
    is_bridge_system_message(msg)
        && msg
            .external_ref
            .as_deref()
            .map(str::trim_start)
            .and_then(|raw| raw.strip_prefix(AUTOPILOT_WORK_EXTERNAL_REF_PREFIX))
            .and_then(|rest| rest.split(':').nth(1))
            == Some(event)
}

/// Returns `true` when `msg` is a hub-generated `autopilot-work:stall:<item>:awaiting_review:...`
/// watchdog review nudge.
fn is_stall_review_wakeup(msg: &Message) -> bool {
    if !is_bridge_system_message(msg) {
        return false;
    }
    let Some(rest) = msg
        .external_ref
        .as_deref()
        .map(str::trim_start)
        .and_then(|raw| raw.strip_prefix(AUTOPILOT_WORK_EXTERNAL_REF_PREFIX))
        .and_then(|raw| raw.strip_prefix("stall:"))
    else {
        return false;
    };
    let mut parts = rest.rsplitn(4, ':');
    let _attempt = parts.next();
    let _day = parts.next();
    parts.next() == Some("awaiting_review") && parts.next().is_some_and(|id| !id.is_empty())
}

/// How an `@all` message reaches `agent` when its project has a triage lead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadRouting {
    /// No lead applies (no lead, no `@all`, the lead broadcast it, or `agent` is named directly).
    NotApplicable,
    /// `agent` is the lead and should triage this `@all` message for the whole roster.
    LeadTriage,
    /// `agent` was only reached via `@all`; the lead handles it, so skip this agent.
    DeferToLead,
}

/// Returns `true` when `msg` names `agent` directly by `@agent_id` or `@display_name`.
#[must_use]
pub fn message_names_agent(msg: &Message, agent: &AgentDispatchConfig) -> bool {
    let id_target = agent.agent_id.trim();
    let display_target = agent
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    msg.mentions.iter().any(|m| {
        let handle = m.trim();
        handle.eq_ignore_ascii_case(id_target)
            || display_target.is_some_and(|d| handle.eq_ignore_ascii_case(d))
    })
}

/// Decides whether an `@all` message should go to `agent` directly, to it as triage lead, or be
/// left to the lead. `lead` must already be resolved to an enabled agent allowed on the project.
///
/// Explicit `@handle` mentions always win, and an `@all` authored by the lead itself fans out to
/// everyone (the lead is broadcasting, not asking for triage).
#[must_use]
pub fn resolve_lead_routing(
    msg: &Message,
    agent: &AgentDispatchConfig,
    lead: Option<&str>,
) -> LeadRouting {
    let Some(lead) = lead.map(str::trim).filter(|l| !l.is_empty()) else {
        return LeadRouting::NotApplicable;
    };
    let mentions_all = msg
        .mentions
        .iter()
        .any(|m| m.trim().eq_ignore_ascii_case("all"));
    if !mentions_all
        || msg.author_id.trim().eq_ignore_ascii_case(lead)
        || message_names_agent(msg, agent)
    {
        return LeadRouting::NotApplicable;
    }
    if agent.agent_id.trim().eq_ignore_ascii_case(lead) {
        LeadRouting::LeadTriage
    } else {
        LeadRouting::DeferToLead
    }
}

/// Evaluates whether `msg` explicitly addresses `agent` via `@agent_id`, `@display_name`, or `@all`.
#[must_use]
pub fn message_targets_agent(msg: &Message, agent: &AgentDispatchConfig) -> bool {
    let id_target = agent.agent_id.trim();
    let display_target = agent
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    msg.mentions.iter().any(|m| {
        let handle = m.trim();
        handle.eq_ignore_ascii_case("all")
            || handle.eq_ignore_ascii_case(id_target)
            || display_target.is_some_and(|d| handle.eq_ignore_ascii_case(d))
    })
}

/// Evaluates provenance, self-trigger guard, project allow-list, target matching, and scope resolution.
#[must_use]
pub fn evaluate_trigger(msg: &Message, agent: &AgentDispatchConfig) -> TriggerDecision {
    evaluate_trigger_with_wake_mode(msg, agent, ThreadWakeMode::DirectMentions)
}

/// Evaluates trigger eligibility with an optional per-thread [`ThreadWakeMode`].
///
/// In [`ThreadWakeMode::AllMessages`] mode, any trusted, non-quiet, non-system, non-`sendto:`
/// message in the thread wakes `agent` even without an explicit `@mention` (still respecting
/// self-authored exclusion, project allow-lists, and provenance checks).
#[must_use]
pub fn evaluate_trigger_with_wake_mode(
    msg: &Message,
    agent: &AgentDispatchConfig,
    wake_mode: ThreadWakeMode,
) -> TriggerDecision {
    if !is_trusted_source(msg.source) && !is_bridge_system_message(msg) {
        return TriggerDecision::Skip(SkipReason::UntrustedSource);
    }
    if !is_trusted_role(msg.author_role) {
        return TriggerDecision::Skip(SkipReason::UntrustedAuthorRole);
    }
    if msg
        .author_id
        .trim()
        .eq_ignore_ascii_case(agent.agent_id.trim())
    {
        return TriggerDecision::Skip(SkipReason::SelfAuthored);
    }
    if !agent.allows_project(&msg.project_slug) {
        return TriggerDecision::Skip(SkipReason::ProjectNotAllowed);
    }
    if msg.quiet {
        return TriggerDecision::Skip(SkipReason::NotAddressed);
    }
    let wakes_via_all_messages = wake_mode == ThreadWakeMode::AllMessages
        && msg.channel.trim().starts_with("thread:")
        && msg.source != MessageSource::System
        && !msg
            .external_ref
            .as_deref()
            .is_some_and(|r| r.starts_with(SENDTO_EXTERNAL_REF_PREFIX));
    if !message_targets_agent(msg, agent) && !wakes_via_all_messages {
        return TriggerDecision::Skip(SkipReason::NotAddressed);
    }

    let scope = resolve_scope(&msg.channel, &msg.body);
    let human_triggered =
        msg.author_role == Some(AgentRole::Admin) || is_bridge_system_orch_steer(msg);
    TriggerDecision::Dispatch {
        scope,
        human_triggered,
    }
}

/// Resolves a channel + message body to its persistent session `scope_key` and `reply_channel`.
///
/// Rules:
/// - `thread:<id>` -> `scope_key = "thread:<id>"`, `reply_channel = "thread:<id>"`
/// - `item:<id>` -> `scope_key = "item:<id>"`, `reply_channel = "item:<id>"`
/// - `subagent:<id>` -> `scope_key = "subagent:<id>"`, `reply_channel = "subagent:<id>"`
/// - `reviews` with **exactly one** distinct PR number (`#1548`) -> `scope_key = "pr:1548"`, `reply_channel = "reviews"`
/// - `reviews` with 0 or 2+ PR numbers -> `scope_key = "channel:reviews"`, `reply_channel = "reviews"`
/// - Any other channel `<name>` -> `scope_key = "channel:<name>"`, `reply_channel = "<name>"`
#[must_use]
pub fn resolve_scope(channel: &str, body: &str) -> ResolvedScope {
    let ch = channel.trim();
    if ch.starts_with("thread:")
        || ch.starts_with("item:")
        || ch.starts_with(SUBAGENT_CHANNEL_PREFIX)
    {
        return ResolvedScope {
            scope_key: ch.to_string(),
            reply_channel: ch.to_string(),
        };
    }
    if ch.eq_ignore_ascii_case("reviews") {
        let prs = extract_pr_numbers(body);
        if prs.len() == 1
            && let Some(&pr_num) = prs.iter().next()
        {
            return ResolvedScope {
                scope_key: format!("pr:{pr_num}"),
                reply_channel: "reviews".to_string(),
            };
        }
        return ResolvedScope {
            scope_key: "channel:reviews".to_string(),
            reply_channel: "reviews".to_string(),
        };
    }
    ResolvedScope {
        scope_key: format!("channel:{ch}"),
        reply_channel: ch.to_string(),
    }
}

/// Result of evaluating interactive `bridge_wait` listeners for a target scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaiterStandDown {
    /// No active or in-grace interactive listener covers this scope — dispatcher may proceed.
    None,
    /// An interactive `bridge_wait` is actively blocked and receiving events live — stand down and drop.
    Active,
    /// A recently-ended interactive waiter is inside its grace window until `until` — defer and re-check.
    GraceWindow {
        /// Latest grace expiry timestamp among covering waiters.
        until: Timestamp,
    },
}

/// Evaluates whether an interactive `bridge_wait` listener is active or in its grace window for
/// `(agent_id, project_slug, channel)` at `now`.
///
/// Subagent channels (`subagent:<id>`) never stand down to interactive `bridge_wait` listeners so
/// an interactive listener on the target agent cannot hijack or strand a spawned subagent.
#[must_use]
pub fn evaluate_waiter_standdown(
    waiters: &[ActiveWaiter],
    agent_id: &str,
    project_slug: &str,
    channel: &str,
    now: Timestamp,
) -> WaiterStandDown {
    if channel.trim().starts_with(SUBAGENT_CHANNEL_PREFIX) {
        return WaiterStandDown::None;
    }
    let mut latest_grace: Option<Timestamp> = None;
    for w in waiters {
        if !w.agent_id.eq_ignore_ascii_case(agent_id) {
            continue;
        }
        let project_matches = w
            .project_slug
            .as_deref()
            .is_none_or(|p| p.eq_ignore_ascii_case(project_slug));
        let channel_matches = w
            .channel
            .as_deref()
            .is_none_or(|c| c.eq_ignore_ascii_case(channel));
        if !(project_matches && channel_matches) {
            continue;
        }
        if w.active {
            return WaiterStandDown::Active;
        }
        if !is_expired(&w.grace_until, now).unwrap_or(true)
            && let Ok(ts) = w.grace_until.parse::<Timestamp>()
        {
            latest_grace = Some(latest_grace.map_or(ts, |prev| prev.max(ts)));
        }
    }
    match latest_grace {
        Some(until) => WaiterStandDown::GraceWindow { until },
        None => WaiterStandDown::None,
    }
}

/// Returns `true` if any active or grace-window interactive `bridge_wait` listener covers
/// `(agent_id, project_slug, channel)` at `now`, instructing the dispatcher to stand down.
#[must_use]
pub fn has_active_waiter(
    waiters: &[ActiveWaiter],
    agent_id: &str,
    project_slug: &str,
    channel: &str,
    now: Timestamp,
) -> bool {
    !matches!(
        evaluate_waiter_standdown(waiters, agent_id, project_slug, channel, now),
        WaiterStandDown::None
    )
}

/// Evaluates bounce cap and turn/idle rotation policy for an existing (or absent) route.
#[must_use]
pub fn evaluate_route_policy(
    existing: Option<&SessionRoute>,
    human_triggered: bool,
    agent: &AgentDispatchConfig,
    now: Timestamp,
) -> RoutePolicyDecision {
    let Some(route) = existing else {
        return RoutePolicyDecision::Proceed {
            force_rotate: false,
        };
    };

    if !human_triggered
        && agent.max_agent_bounces > 0
        && route.consecutive_agent_turns >= agent.max_agent_bounces
    {
        return RoutePolicyDecision::BounceCapReached;
    }

    let exceeded_turns = route.turn_count >= agent.rotate_after_turns;
    let exceeded_idle = if agent.rotate_after_idle_secs > 0 && !route.session_id.trim().is_empty() {
        route.updated_at.parse::<Timestamp>().is_ok_and(|updated| {
            let idle_secs = now.as_second().saturating_sub(updated.as_second());
            u64::try_from(idle_secs.max(0)).unwrap_or(0) >= agent.rotate_after_idle_secs
        })
    } else {
        false
    };

    RoutePolicyDecision::Proceed {
        force_rotate: exceeded_turns || exceeded_idle,
    }
}
