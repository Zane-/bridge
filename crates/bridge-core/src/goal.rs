//! Long-running project objectives ("Goals"), many-to-many links, and append-only evidence.
//!
//! Only hub-measured evidence (backed by a passing `verification_runs` row on the same project
//! and suite) moves a numeric goal's `current_value`. Agent-reported numbers are recorded strictly
//! as `hypothesis` entries and never advance progress. Qualitative (`checklist`) goals advance
//! only when an admin checks items off.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{BridgeError, BridgeResult};

/// Maximum goal title length (characters).
pub const MAX_GOAL_TITLE_CHARS: usize = 200;
/// Maximum goal statement length (characters).
pub const MAX_GOAL_STATEMENT_CHARS: usize = 4_000;
/// Maximum operator steering focus length (characters).
pub const MAX_GOAL_STEERING_FOCUS_CHARS: usize = 1_000;
/// Maximum metric name length (characters).
pub const MAX_GOAL_METRIC_NAME_CHARS: usize = 100;
/// Maximum metric unit length (characters).
pub const MAX_GOAL_METRIC_UNIT_CHARS: usize = 32;
/// Maximum verify suite name length (characters).
pub const MAX_GOAL_SUITE_NAME_CHARS: usize = 64;
/// Maximum checklist items per qualitative goal.
pub const MAX_GOAL_CHECKLIST_ITEMS: usize = 50;
/// Maximum characters per checklist item text.
pub const MAX_GOAL_CHECKLIST_TEXT_CHARS: usize = 300;
/// Maximum characters per checklist proof note.
pub const MAX_GOAL_CHECKLIST_PROOF_CHARS: usize = 500;
/// Maximum characters per evidence summary.
pub const MAX_GOAL_EVIDENCE_SUMMARY_CHARS: usize = 2_000;
/// Maximum goals stored per project.
pub const MAX_GOALS_PER_PROJECT: usize = 200;
/// Default daily turn budget per goal (decided in `apr-7c14ea21`).
pub const DEFAULT_GOAL_DAILY_TURN_BUDGET: u32 = 10;
/// Maximum daily turn budget per goal.
pub const MAX_GOAL_DAILY_TURN_BUDGET: u32 = 500;
/// Default flat check-ins before auto-pausing a goal.
pub const DEFAULT_STOP_AFTER_FLAT_CHECKINS: u32 = 3;
/// Maximum flat check-ins setting.
pub const MAX_STOP_AFTER_FLAT_CHECKINS: u32 = 50;
/// Default max concurrent tasks dispatched by goal auto-drive.
pub const DEFAULT_GOAL_MAX_CONCURRENT_TASKS: u32 = 2;
/// Minimum allowed value for [`GoalAutonomy::max_concurrent_tasks`].
pub const MIN_GOAL_MAX_CONCURRENT_TASKS: u32 = 1;
/// Maximum allowed value for [`GoalAutonomy::max_concurrent_tasks`].
pub const MAX_GOAL_MAX_CONCURRENT_TASKS: u32 = 8;
/// Maximum number of crew members explicitly assigned to a single goal.
pub const MAX_GOAL_CREW_MEMBERS: usize = 16;
/// Maximum character length of a crew member `agent_id`.
pub const MAX_GOAL_CREW_AGENT_ID_CHARS: usize = 128;
/// Default evidence rows returned when listing a goal's timeline.
pub const DEFAULT_GOAL_EVIDENCE_LIMIT: usize = 100;
/// Maximum evidence rows returned per query.
pub const MAX_GOAL_EVIDENCE_LIMIT: usize = 500;
/// Ratio threshold (`max / min`) above which numeric progress displays on a base-10 log scale.
pub const LOG_SCALE_RATIO_THRESHOLD: f64 = 10.0;

macro_rules! impl_str_enum {
    ($ty:ty, $label:literal, [ $( $variant:ident => $str:literal ),+ $(,)? ]) => {
        impl $ty {
            /// Canonical `snake_case` string representation.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $str, )+
                }
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $ty {
            type Err = BridgeError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s.trim().to_ascii_lowercase().as_str() {
                    $( $str => Ok(Self::$variant), )+
                    other => Err(BridgeError::InvalidInput(format!(
                        "invalid {} '{other}'", $label
                    ))),
                }
            }
        }
    };
}

/// How a goal measures progress.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalKind {
    /// Numeric metric moved solely by hub-measured verification runs.
    #[default]
    Numeric,
    /// Qualitative checklist ticked solely by a human admin.
    Checklist,
}

impl_str_enum!(GoalKind, "goal kind", [
    Numeric => "numeric",
    Checklist => "checklist",
]);

/// Whether lower or higher numeric values represent progress toward target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalDirection {
    /// Lower is better (e.g. latency, bundle size, failure rate).
    Lower,
    /// Higher is better (e.g. throughput, coverage, hit rate).
    Higher,
}

impl_str_enum!(GoalDirection, "goal direction", [
    Lower => "lower",
    Higher => "higher",
]);

/// Lifecycle state of a [`Goal`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    /// Newly proposed goal awaiting human approval and baseline.
    #[default]
    Draft,
    /// Actively tracked goal.
    Active,
    /// Target met and signed off by a human.
    Met,
    /// Stopped after flat check-ins without improvement.
    Stalled,
    /// Temporarily halted by human or agent.
    Paused,
    /// Archived historical goal.
    Archived,
}

impl_str_enum!(GoalStatus, "goal status", [
    Draft => "draft",
    Active => "active",
    Met => "met",
    Stalled => "stalled",
    Paused => "paused",
    Archived => "archived",
]);

/// Target entity kind linked from a goal via `goal_links`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalLinkKind {
    /// Roadmap milestone (`milestones.id`).
    Milestone,
    /// Work item (`work_items.id`: task, PR, bug, design, discussion).
    Item,
    /// Forum thread (`forum_threads.id`).
    Thread,
}

impl_str_enum!(GoalLinkKind, "goal link kind", [
    Milestone => "milestone",
    Item => "item",
    Thread => "thread",
]);

/// Origin and trust class of an append-only [`GoalEvidence`] entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalEvidenceSource {
    /// Recorded against a passing hub verification run on the same project/suite; advances `current_value`.
    HubMeasured,
    /// Agent- or human-reported unverified estimate; never moves `current_value`.
    Hypothesis,
    /// Audit row emitted when an admin toggles a checklist item on a qualitative goal.
    Checklist,
}

impl_str_enum!(GoalEvidenceSource, "goal evidence source", [
    HubMeasured => "hub_measured",
    Hypothesis => "hypothesis",
    Checklist => "checklist",
]);

/// Check-in scheduling cadence stored on a goal (executed by future Autopilot round wiring).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalCheckinCadence {
    /// Only triggered manually via "Run check-in now".
    #[default]
    Manual,
    /// Scheduled every 6 hours.
    #[serde(rename = "every_6h", alias = "every6h")]
    Every6h,
    /// Scheduled daily.
    Daily,
    /// Triggered after merges affecting the goal.
    OnMerge,
}

impl_str_enum!(GoalCheckinCadence, "goal check-in cadence", [
    Manual => "manual",
    Every6h => "every_6h",
    Daily => "daily",
    OnMerge => "on_merge",
]);

/// One qualitative step on a [`GoalKind::Checklist`] goal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalChecklistItem {
    /// Stable identifier (generated automatically when omitted).
    #[serde(default)]
    pub id: String,
    /// Human-readable requirement text.
    pub text: String,
    /// Whether a human admin has checked this step off.
    #[serde(default)]
    pub done: bool,
    /// Optional commit SHA, test name, or attachment link proving completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
}

/// Many-to-many link connecting a goal to a milestone, work item, or forum thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalLink {
    /// Owning goal ID.
    pub goal_id: String,
    /// Linked entity type.
    pub target_kind: GoalLinkKind,
    /// Linked entity ID in the same project.
    pub target_id: String,
    /// Optional qualitative checklist item ID within the goal targeted by this link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checklist_item_id: Option<String>,
    /// Handle that added the link.
    pub created_by: String,
    /// RFC 3339 UTC timestamp.
    pub created_at: String,
}

/// Autonomy preset governing how far agents may act on a goal without a human.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalAutonomyLevel {
    /// Read-only advice and check-ins; no agent-triggered edits or auto-drive.
    Advise,
    /// Agents may plan, create tasks/milestones, edit in worktrees, and open PRs for approval.
    #[default]
    PlanAndBuild,
    /// Full autonomous execution including auto-drive, auto-merge (within project limits), and
    /// daily budget auto-resume.
    FullAuto,
}

impl_str_enum!(GoalAutonomyLevel, "goal autonomy level", [
    Advise => "advise",
    PlanAndBuild => "plan_and_build",
    FullAuto => "full_auto",
]);

/// Role assigned to an agent inside a goal's crew or meeting participant list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalCrewRole {
    /// Coordinates planning, breaks down milestones, and acts as default meeting Scribe.
    Lead,
    /// Implements queued work items and submits PRs.
    Builder,
    /// Challenges assumptions, spots edge cases, and reviews changes.
    Critic,
    /// Investigates unknowns, benchmarks, and experiments.
    Researcher,
    /// General-purpose contributor.
    #[default]
    General,
}

impl_str_enum!(GoalCrewRole, "goal crew role", [
    Lead => "lead",
    Builder => "builder",
    Critic => "critic",
    Researcher => "researcher",
    General => "general",
]);

/// One agent assigned to a goal's crew with a role.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GoalCrewMember {
    /// Agent handle.
    pub agent_id: String,
    /// Role played on this goal.
    #[serde(default)]
    pub role: GoalCrewRole,
}

const fn default_true() -> bool {
    true
}

const fn default_max_concurrent_tasks() -> u32 {
    DEFAULT_GOAL_MAX_CONCURRENT_TASKS
}

/// How much agents may do on one goal's work without a human. Only the hub owner may change it.
///
/// A goal never has more autonomy than its project: all switches work within the project's
/// own autonomous-mode, allowlist, and auto-merge settings.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalAutonomy {
    /// High-level autonomy preset synced with `agent_edits` and default execution flags.
    #[serde(default)]
    pub autonomy_level: GoalAutonomyLevel,
    /// Another agent's message may start an editing turn on this goal's work, when the project's
    /// autonomous mode also allows it.
    #[serde(default = "default_true")]
    pub agent_edits: bool,
    /// Automatically hand out ready linked work items via the work queue and watchdog.
    #[serde(default)]
    pub auto_drive: bool,
    /// The goal's PRs may auto-merge, when the project's auto-merge also allows it. Otherwise
    /// each one needs an approval card (`apr-30da9e53`).
    #[serde(default)]
    pub auto_merge: bool,
    /// Automatically resume `BudgetExhausted` pauses on UTC day rollover.
    #[serde(default)]
    pub auto_resume_daily: bool,
    /// Maximum concurrent tasks goal auto-drive may keep active at once (`1..=8`).
    #[serde(default = "default_max_concurrent_tasks")]
    pub max_concurrent_tasks: u32,
    /// Optional explicit crew of agents and roles (empty lets the hub pick project agents).
    #[serde(default)]
    pub crew: Vec<GoalCrewMember>,
}

impl Default for GoalAutonomy {
    fn default() -> Self {
        Self {
            autonomy_level: GoalAutonomyLevel::PlanAndBuild,
            agent_edits: true,
            auto_drive: false,
            auto_merge: false,
            auto_resume_daily: false,
            max_concurrent_tasks: DEFAULT_GOAL_MAX_CONCURRENT_TASKS,
            crew: Vec::new(),
        }
    }
}

/// Partial update of a goal's [`GoalAutonomy`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateGoalAutonomy {
    /// New value for [`GoalAutonomy::autonomy_level`].
    #[serde(default)]
    pub autonomy_level: Option<GoalAutonomyLevel>,
    /// New value for [`GoalAutonomy::agent_edits`].
    #[serde(default)]
    pub agent_edits: Option<bool>,
    /// New value for [`GoalAutonomy::auto_drive`].
    #[serde(default)]
    pub auto_drive: Option<bool>,
    /// New value for [`GoalAutonomy::auto_merge`].
    #[serde(default)]
    pub auto_merge: Option<bool>,
    /// New value for [`GoalAutonomy::auto_resume_daily`].
    #[serde(default)]
    pub auto_resume_daily: Option<bool>,
    /// New value for [`GoalAutonomy::max_concurrent_tasks`] (`1..=8`).
    #[serde(default)]
    pub max_concurrent_tasks: Option<u32>,
    /// Replacement list for [`GoalAutonomy::crew`] (case-insensitively deduplicated, max 16).
    #[serde(default)]
    pub crew: Option<Vec<GoalCrewMember>>,
}

/// Validates [`GoalAutonomy::max_concurrent_tasks`] is within `1..=8`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if out of bounds.
pub fn validate_max_concurrent_tasks(value: u32) -> BridgeResult<u32> {
    if !(MIN_GOAL_MAX_CONCURRENT_TASKS..=MAX_GOAL_MAX_CONCURRENT_TASKS).contains(&value) {
        return Err(BridgeError::InvalidInput(format!(
            "max_concurrent_tasks must be between {MIN_GOAL_MAX_CONCURRENT_TASKS} and {MAX_GOAL_MAX_CONCURRENT_TASKS}"
        )));
    }
    Ok(value)
}

/// Trims, validates, and case-insensitively deduplicates a list of [`GoalCrewMember`] entries.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if any `agent_id` is empty/too long or more than
/// [`MAX_GOAL_CREW_MEMBERS`] distinct agents are specified.
pub fn normalize_goal_crew(raw: Vec<GoalCrewMember>) -> BridgeResult<Vec<GoalCrewMember>> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len().min(MAX_GOAL_CREW_MEMBERS));
    for member in raw {
        let trimmed = member.agent_id.trim();
        if trimmed.is_empty() {
            return Err(BridgeError::InvalidInput(
                "crew member agent_id must not be empty".to_string(),
            ));
        }
        if trimmed.chars().count() > MAX_GOAL_CREW_AGENT_ID_CHARS {
            return Err(BridgeError::InvalidInput(format!(
                "crew member agent_id exceeds {MAX_GOAL_CREW_AGENT_ID_CHARS} characters"
            )));
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            if out.len() >= MAX_GOAL_CREW_MEMBERS {
                return Err(BridgeError::InvalidInput(format!(
                    "crew cannot exceed {MAX_GOAL_CREW_MEMBERS} members"
                )));
            }
            out.push(GoalCrewMember {
                agent_id: trimmed.to_string(),
                role: member.role,
            });
        }
    }
    Ok(out)
}

/// Applies a partial [`UpdateGoalAutonomy`] patch to `current`, validating bounds and keeping
/// `autonomy_level`, `agent_edits`, and execution flags consistent.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on contradictory `autonomy_level`/`agent_edits` pairs or
/// invalid `max_concurrent_tasks`/`crew` inputs.
pub fn apply_goal_autonomy_patch(
    current: &GoalAutonomy,
    patch: &UpdateGoalAutonomy,
) -> BridgeResult<GoalAutonomy> {
    if patch.autonomy_level == Some(GoalAutonomyLevel::Advise) && patch.agent_edits == Some(true) {
        return Err(BridgeError::InvalidInput(
            "autonomy_level 'advise' cannot be combined with agent_edits = true".to_string(),
        ));
    }
    if matches!(
        patch.autonomy_level,
        Some(GoalAutonomyLevel::PlanAndBuild | GoalAutonomyLevel::FullAuto)
    ) && patch.agent_edits == Some(false)
    {
        return Err(BridgeError::InvalidInput(
            "autonomy_level 'plan_and_build'/'full_auto' cannot be combined with agent_edits = false"
                .to_string(),
        ));
    }

    let mut next = current.clone();
    if let Some(level) = patch.autonomy_level {
        next.autonomy_level = level;
        match level {
            GoalAutonomyLevel::Advise => {
                next.agent_edits = false;
                next.auto_drive = false;
            }
            GoalAutonomyLevel::PlanAndBuild => {
                next.agent_edits = true;
            }
            GoalAutonomyLevel::FullAuto => {
                next.agent_edits = true;
                next.auto_drive = true;
                next.auto_merge = true;
                next.auto_resume_daily = true;
            }
        }
    }

    if let Some(auto_merge) = patch.auto_merge {
        next.auto_merge = auto_merge;
    }
    if let Some(auto_drive) = patch.auto_drive {
        next.auto_drive = auto_drive;
    }
    if let Some(auto_resume_daily) = patch.auto_resume_daily {
        next.auto_resume_daily = auto_resume_daily;
    }
    if let Some(agent_edits) = patch.agent_edits {
        if agent_edits {
            next.agent_edits = true;
            if next.autonomy_level == GoalAutonomyLevel::Advise {
                next.autonomy_level = GoalAutonomyLevel::PlanAndBuild;
            }
        } else {
            next.agent_edits = false;
            next.autonomy_level = GoalAutonomyLevel::Advise;
            next.auto_drive = false;
        }
    }

    if next.autonomy_level == GoalAutonomyLevel::Advise {
        next.agent_edits = false;
        next.auto_drive = false;
    }

    if let Some(max_tasks) = patch.max_concurrent_tasks {
        next.max_concurrent_tasks = validate_max_concurrent_tasks(max_tasks)?;
    }
    if let Some(ref crew) = patch.crew {
        next.crew = normalize_goal_crew(crew.clone())?;
    }
    Ok(next)
}

/// First-class long-running project goal.
///
/// Note that `current_value` is strictly server-owned and updated solely when a
/// [`GoalEvidenceSource::HubMeasured`] row is appended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    /// Unique goal UUID.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Concise goal title (e.g. `"Make Bridge MCP 100× faster"`).
    pub title: String,
    /// Goal statement and non-negotiable constraints.
    #[serde(default)]
    pub statement: String,
    /// Numeric benchmark vs qualitative human-ticked checklist.
    pub kind: GoalKind,
    /// Lifecycle state.
    pub status: GoalStatus,
    /// Numeric metric label (e.g. `"p95 tool latency"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric_name: Option<String>,
    /// Numeric metric unit (e.g. `"ms"`, `"s"`, `"%"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric_unit: Option<String>,
    /// Improvement direction for numeric goals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<GoalDirection>,
    /// Name of the admin-defined verification suite producing measurements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_suite: Option<String>,
    /// Baseline numeric reading (initialized by creator or first `hub_measured` entry).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_value: Option<f64>,
    /// Latest hub-measured reading. Never modified by `UpdateGoal` or hypotheses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<f64>,
    /// Target numeric reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_value: Option<f64>,
    /// Checklist steps for qualitative goals.
    #[serde(default)]
    pub checklist: Vec<GoalChecklistItem>,
    /// Maximum agent turns per UTC day allowed for this goal (`apr-7c14ea21`).
    pub daily_turn_budget: u32,
    /// Check-in cadence.
    pub checkin_cadence: GoalCheckinCadence,
    /// Consecutive flat check-ins before auto-pausing.
    pub stop_after_flat_checkins: u32,
    /// Optional dedicated forum thread ID for structured check-in rounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// What agents may do on this goal without a human.
    #[serde(default)]
    pub autonomy: GoalAutonomy,
    /// Stop reason recorded when a check-in paused this goal (cleared on resume).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_reason: Option<crate::goal_checkin::GoalStopReason>,
    /// RFC 3339 UTC timestamp when a check-in paused this goal (cleared on resume).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at: Option<String>,
    /// Optional operator steering focus note guiding agents and meetings on this goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steering_focus: Option<String>,
    /// Live count of non-retired dispatched turns against this goal's scopes today (UTC).
    #[serde(default)]
    pub turns_used_today: u32,
    /// Live per-agent breakdown of today's non-retired dispatched turns against this goal.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub turns_by_agent: BTreeMap<String, u32>,
    /// Handle that proposed/created the goal.
    pub created_by: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last update timestamp.
    pub updated_at: String,
    /// Server-computed progress percentage (`0..=100`), or `None` when not yet measurable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_pct: Option<u8>,
    /// Whether `progress_pct` was computed on a base-10 log scale (`max/min >= 10`).
    #[serde(default)]
    pub uses_log_scale: bool,
    /// Attached many-to-many links.
    #[serde(default)]
    pub links: Vec<GoalLink>,
}

/// Immutable append-only evidence checkpoint linked to a [`Goal`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalEvidence {
    /// Unique evidence UUID.
    pub id: String,
    /// Owning goal ID.
    pub goal_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Trust classification of this entry.
    pub source: GoalEvidenceSource,
    /// Numeric measurement or hypothesis value (required for numeric `hub_measured`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// Backing hub verification run ID (required for `hub_measured`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_run_id: Option<String>,
    /// Commit SHA associated with this evidence entry (auto-populated from verification run).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    /// Optional same-project attachment ID (benchmark log, chart, screenshot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,
    /// Human-readable summary of the checkpoint or hypothesis.
    #[serde(default)]
    pub summary: String,
    /// Actor handle that recorded this entry.
    pub recorded_by: String,
    /// RFC 3339 UTC timestamp.
    pub created_at: String,
}

/// Input DTO for creating a new goal.
///
/// Intentionally omits `current_value`: only `hub_measured` evidence may set it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateGoal {
    /// Owning project slug.
    pub project_slug: String,
    /// Concise goal title.
    pub title: String,
    /// Detailed statement and constraints.
    #[serde(default)]
    pub statement: String,
    /// Measurement mode.
    #[serde(default)]
    pub kind: GoalKind,
    /// Initial lifecycle status (non-admins are restricted to `draft`).
    #[serde(default)]
    pub status: Option<GoalStatus>,
    /// Numeric metric name.
    #[serde(default)]
    pub metric_name: Option<String>,
    /// Numeric metric unit.
    #[serde(default)]
    pub metric_unit: Option<String>,
    /// Improvement direction (`lower` or `higher`).
    #[serde(default)]
    pub direction: Option<GoalDirection>,
    /// Admin-defined verification suite name.
    #[serde(default)]
    pub verify_suite: Option<String>,
    /// Optional initial baseline value.
    #[serde(default)]
    pub baseline_value: Option<f64>,
    /// Target value (for numeric goals).
    #[serde(default)]
    pub target_value: Option<f64>,
    /// Qualitative checklist items.
    #[serde(default)]
    pub checklist: Vec<GoalChecklistItem>,
    /// Daily turn budget (defaults to [`DEFAULT_GOAL_DAILY_TURN_BUDGET`]).
    #[serde(default)]
    pub daily_turn_budget: Option<u32>,
    /// Check-in cadence (defaults to [`GoalCheckinCadence::Manual`]).
    #[serde(default)]
    pub checkin_cadence: Option<GoalCheckinCadence>,
    /// Flat check-in auto-pause threshold (defaults to [`DEFAULT_STOP_AFTER_FLAT_CHECKINS`]).
    #[serde(default)]
    pub stop_after_flat_checkins: Option<u32>,
    /// Optional same-project forum thread ID.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Handle creating the goal.
    pub created_by: String,
}

/// Partial update DTO for an existing goal.
///
/// Intentionally omits `current_value`: only `hub_measured` evidence may modify it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct UpdateGoal {
    /// Updated title.
    #[serde(default)]
    pub title: Option<String>,
    /// Updated statement.
    #[serde(default)]
    pub statement: Option<String>,
    /// Updated lifecycle status.
    #[serde(default)]
    pub status: Option<GoalStatus>,
    /// Updated metric name.
    #[serde(default)]
    pub metric_name: Option<String>,
    /// Clear `metric_name`.
    #[serde(default)]
    pub clear_metric_name: bool,
    /// Updated metric unit.
    #[serde(default)]
    pub metric_unit: Option<String>,
    /// Clear `metric_unit`.
    #[serde(default)]
    pub clear_metric_unit: bool,
    /// Updated direction.
    #[serde(default)]
    pub direction: Option<GoalDirection>,
    /// Updated verify suite name.
    #[serde(default)]
    pub verify_suite: Option<String>,
    /// Clear `verify_suite`.
    #[serde(default)]
    pub clear_verify_suite: bool,
    /// Updated baseline value.
    #[serde(default)]
    pub baseline_value: Option<f64>,
    /// Clear `baseline_value`.
    #[serde(default)]
    pub clear_baseline_value: bool,
    /// Updated target value.
    #[serde(default)]
    pub target_value: Option<f64>,
    /// Clear `target_value`.
    #[serde(default)]
    pub clear_target_value: bool,
    /// Replacement checklist (ticking/unticking `done` requires admin).
    #[serde(default)]
    pub checklist: Option<Vec<GoalChecklistItem>>,
    /// Updated daily turn budget.
    #[serde(default)]
    pub daily_turn_budget: Option<u32>,
    /// Updated check-in cadence.
    #[serde(default)]
    pub checkin_cadence: Option<GoalCheckinCadence>,
    /// Updated flat check-in pause threshold.
    #[serde(default)]
    pub stop_after_flat_checkins: Option<u32>,
    /// Set dedicated check-in thread ID.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Clear dedicated check-in thread ID.
    #[serde(default)]
    pub clear_thread_id: bool,
    /// Updated operator steering focus note (admin-only).
    #[serde(default)]
    pub steering_focus: Option<String>,
    /// Clear operator steering focus note (admin-only).
    #[serde(default)]
    pub clear_steering_focus: bool,
}

/// Filter options for listing goals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalFilter {
    /// Owning project slug.
    pub project_slug: String,
    /// Optional status filter.
    #[serde(default)]
    pub status: Option<GoalStatus>,
}

/// Input DTO for adding a many-to-many link on a goal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddGoalLink {
    /// Target goal ID.
    pub goal_id: String,
    /// Target entity kind (`milestone`, `item`, or `thread`).
    pub target_kind: GoalLinkKind,
    /// Target entity ID in the same project.
    pub target_id: String,
    /// Optional qualitative checklist item ID within the goal targeted by this link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checklist_item_id: Option<String>,
    /// Actor adding the link.
    pub created_by: String,
}

/// Input DTO for appending an immutable [`GoalEvidence`] record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordGoalEvidence {
    /// Target goal ID.
    pub goal_id: String,
    /// Trust classification (`hub_measured` requires admin + passing verification run).
    pub source: GoalEvidenceSource,
    /// Numeric value (finite; required for `hub_measured`).
    #[serde(default)]
    pub value: Option<f64>,
    /// Backing hub verification run ID (required for `hub_measured`).
    #[serde(default)]
    pub verification_run_id: Option<String>,
    /// Optional commit SHA (must match verification run SHA when `hub_measured`).
    #[serde(default)]
    pub commit_sha: Option<String>,
    /// Optional same-project attachment ID.
    #[serde(default)]
    pub attachment_id: Option<String>,
    /// Concise checkpoint summary or hypothesis rationale.
    #[serde(default)]
    pub summary: String,
    /// Actor handle recording the evidence.
    pub recorded_by: String,
}

/// Computes `(progress_pct, uses_log_scale)` without mutating goal state.
///
/// For numeric goals where `baseline` and `target` are strictly positive and differ by at least
/// [`LOG_SCALE_RATIO_THRESHOLD`] (10×), progress uses a base-10 log scale so a 6.2× speedup
/// toward a 100× goal reads honestly as `~40%` instead of `~84%`.
#[must_use]
pub fn compute_goal_progress(
    kind: GoalKind,
    direction: Option<GoalDirection>,
    baseline: Option<f64>,
    current: Option<f64>,
    target: Option<f64>,
    checklist: &[GoalChecklistItem],
) -> (Option<u8>, bool) {
    match kind {
        GoalKind::Checklist => {
            if checklist.is_empty() {
                return (None, false);
            }
            let done = checklist.iter().filter(|item| item.done).count();
            let pct = ((done * 100) + (checklist.len() / 2)) / checklist.len();
            let clamped = u8::try_from(pct.min(100)).unwrap_or(100);
            (Some(clamped), false)
        }
        GoalKind::Numeric => {
            let Some(c) = current else {
                return (None, false);
            };
            if !c.is_finite() {
                return (None, false);
            }
            let Some(t) = target else {
                return (None, false);
            };
            if !t.is_finite() {
                return (None, false);
            }
            let Some(b) = baseline else {
                // First reading already at or past target (baseline intentionally left unset).
                let met = match direction {
                    Some(GoalDirection::Lower) => c <= t,
                    Some(GoalDirection::Higher) => c >= t,
                    None => false,
                };
                return if met {
                    (Some(100), false)
                } else {
                    (None, false)
                };
            };
            if !b.is_finite() || (t - b).abs() <= f64::EPSILON {
                return (None, false);
            }
            if let Some(dir) = direction {
                match dir {
                    GoalDirection::Lower if t >= b => return (None, false),
                    GoalDirection::Higher if t <= b => return (None, false),
                    _ => {}
                }
            }
            let (ratio, uses_log) = if b > 0.0 && t > 0.0 && c > 0.0 {
                let min_ref = b.min(t);
                let max_ref = b.max(t);
                if max_ref / min_ref >= LOG_SCALE_RATIO_THRESHOLD {
                    let num = c.log10() - b.log10();
                    let den = t.log10() - b.log10();
                    (num / den, true)
                } else {
                    ((c - b) / (t - b), false)
                }
            } else {
                ((c - b) / (t - b), false)
            };
            if !ratio.is_finite() {
                return (None, uses_log);
            }
            let clamped_ratio = ratio.clamp(0.0, 1.0);
            let pct = (clamped_ratio * 100.0).round();
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let mut rounded = (pct as u8).min(100);
            if clamped_ratio < 1.0 && rounded == 100 {
                rounded = 99;
            }
            (Some(rounded), uses_log)
        }
    }
}

/// Validates a finite numeric reading.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `value` is `NaN` or infinite.
pub fn validate_finite_number(field: &str, value: f64) -> BridgeResult<f64> {
    if !value.is_finite() {
        return Err(BridgeError::InvalidInput(format!(
            "{field} must be a finite number"
        )));
    }
    Ok(value)
}

/// Validates numeric direction/baseline/target compatibility when present.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if either bound is non-finite, equal, or inverted for
/// `direction`.
pub fn validate_numeric_bounds(
    direction: Option<GoalDirection>,
    baseline: Option<f64>,
    target: Option<f64>,
) -> BridgeResult<()> {
    if let Some(b) = baseline {
        validate_finite_number("baseline_value", b)?;
    }
    if let Some(t) = target {
        validate_finite_number("target_value", t)?;
    }
    if let (Some(b), Some(t)) = (baseline, target) {
        if (t - b).abs() <= f64::EPSILON {
            return Err(BridgeError::InvalidInput(
                "target_value must differ from baseline_value".to_string(),
            ));
        }
        if let Some(dir) = direction {
            match dir {
                GoalDirection::Lower if t >= b => {
                    return Err(BridgeError::InvalidInput(
                        "for direction 'lower', target_value must be less than baseline_value"
                            .to_string(),
                    ));
                }
                GoalDirection::Higher if t <= b => {
                    return Err(BridgeError::InvalidInput(
                        "for direction 'higher', target_value must be greater than baseline_value"
                            .to_string(),
                    ));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Enforces non-admin creation restrictions (draft-only, no pre-ticked checklist items).
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] if a non-admin requests a non-`draft` status or pre-ticked
/// qualitative checklist items.
pub fn authorize_goal_create(
    is_admin: bool,
    status: Option<GoalStatus>,
    kind: GoalKind,
    checklist: &[GoalChecklistItem],
) -> BridgeResult<GoalStatus> {
    let target_status = status.unwrap_or(GoalStatus::Draft);
    if !is_admin {
        if target_status != GoalStatus::Draft {
            return Err(BridgeError::Forbidden);
        }
        if kind == GoalKind::Checklist && checklist.iter().any(|item| item.done) {
            return Err(BridgeError::Forbidden);
        }
    }
    Ok(target_status)
}

/// Returns `true` if `patch` alters any field other than `status`.
fn patch_touches_goal_fields(patch: &UpdateGoal) -> bool {
    patch.title.is_some()
        || patch.statement.is_some()
        || patch.metric_name.is_some()
        || patch.clear_metric_name
        || patch.metric_unit.is_some()
        || patch.clear_metric_unit
        || patch.direction.is_some()
        || patch.verify_suite.is_some()
        || patch.clear_verify_suite
        || patch.baseline_value.is_some()
        || patch.clear_baseline_value
        || patch.target_value.is_some()
        || patch.clear_target_value
        || patch.checklist.is_some()
        || patch.daily_turn_budget.is_some()
        || patch.checkin_cadence.is_some()
        || patch.stop_after_flat_checkins.is_some()
        || patch.thread_id.is_some()
        || patch.clear_thread_id
        || patch.steering_focus.is_some()
        || patch.clear_steering_focus
}

fn norm_opt_str(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn checklist_item_unchanged(prev: &GoalChecklistItem, next: &GoalChecklistItem) -> bool {
    prev.done == next.done
        && prev.text.trim() == next.text.trim()
        && norm_opt_str(prev.proof.as_deref()) == norm_opt_str(next.proof.as_deref())
}

/// Enforces non-admin update restrictions atomically against the freshly read `existing` row:
/// - In `draft`, non-admins may refine the proposal except setting non-`draft` status, adding or
///   ticking checklist items, or unticking, removing, or editing items already marked `done`.
/// - Once a goal leaves `draft`, non-admins may **only** pause an `active` goal (`active ->
///   paused`); every other status change and every field edit (title, statement, cadence,
///   checklist, metric definition, bounds, budget, stop threshold, thread) is admin-only.
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] if a non-admin attempts a restricted change.
pub fn authorize_goal_update(
    is_admin: bool,
    existing: &Goal,
    patch: &UpdateGoal,
) -> BridgeResult<()> {
    if is_admin {
        return Ok(());
    }
    if patch.steering_focus.is_some() || patch.clear_steering_focus {
        return Err(BridgeError::Forbidden);
    }
    if existing.status == GoalStatus::Draft {
        if let Some(next_status) = patch.status
            && next_status != GoalStatus::Draft
        {
            return Err(BridgeError::Forbidden);
        }
        if let Some(ref next_items) = patch.checklist {
            // Every item already ticked (by an admin) must stay present, ticked, and unchanged.
            for prev in existing.checklist.iter().filter(|item| item.done) {
                let prev_id = prev.id.trim();
                if prev_id.is_empty() {
                    return Err(BridgeError::Forbidden);
                }
                let mut matched = false;
                for next in next_items.iter().filter(|item| item.id.trim() == prev_id) {
                    if !checklist_item_unchanged(prev, next) {
                        return Err(BridgeError::Forbidden);
                    }
                    matched = true;
                }
                if !matched {
                    return Err(BridgeError::Forbidden);
                }
            }
            // Any ticked item in the patch must match an already-ticked stored item unchanged.
            for next in next_items.iter().filter(|item| item.done) {
                let next_id = next.id.trim();
                if next_id.is_empty() {
                    return Err(BridgeError::Forbidden);
                }
                let preserved = existing.checklist.iter().any(|prev| {
                    prev.done && prev.id.trim() == next_id && checklist_item_unchanged(prev, next)
                });
                if !preserved {
                    return Err(BridgeError::Forbidden);
                }
            }
        }
        return Ok(());
    }
    if patch_touches_goal_fields(patch) {
        return Err(BridgeError::Forbidden);
    }
    match patch.status {
        None => Ok(()),
        Some(next) if next == existing.status => Ok(()),
        Some(GoalStatus::Paused) if existing.status == GoalStatus::Active => Ok(()),
        Some(_) => Err(BridgeError::Forbidden),
    }
}

/// Enforces evidence trust boundaries: non-admins may only record `hypothesis` entries.
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] if a non-admin submits `hub_measured`, or
/// [`BridgeError::InvalidInput`] if `checklist` is submitted directly.
pub fn authorize_goal_evidence(is_admin: bool, source: GoalEvidenceSource) -> BridgeResult<()> {
    match source {
        GoalEvidenceSource::Hypothesis => Ok(()),
        GoalEvidenceSource::HubMeasured if is_admin => Ok(()),
        GoalEvidenceSource::HubMeasured => Err(BridgeError::Forbidden),
        GoalEvidenceSource::Checklist => Err(BridgeError::InvalidInput(
            "checklist evidence is recorded automatically when updating checklist items"
                .to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_log_scale_progress_reports_honest_100x_percentage() {
        // 420 -> 68 -> 4.2 is a 6.18x speedup toward 100x: log10(420/68)/log10(100) ≈ 39.5% -> 40%.
        let (pct, is_log) = compute_goal_progress(
            GoalKind::Numeric,
            Some(GoalDirection::Lower),
            Some(420.0),
            Some(68.0),
            Some(4.2),
            &[],
        );
        assert!(is_log);
        assert_eq!(pct, Some(40));

        // Near-target value rounds to 99%, never premature 100%, until actually <= target.
        assert_eq!(
            compute_goal_progress(
                GoalKind::Numeric,
                Some(GoalDirection::Lower),
                Some(420.0),
                Some(4.28),
                Some(4.2),
                &[],
            ),
            (Some(99), true)
        );
        // Unset baseline where first reading already meets/beats target reads 100%.
        assert_eq!(
            compute_goal_progress(
                GoalKind::Numeric,
                Some(GoalDirection::Lower),
                None,
                Some(8.0),
                Some(10.0),
                &[],
            ),
            (Some(100), false)
        );
    }

    #[test]
    fn numeric_linear_progress_clamps_and_respects_higher_direction() {
        let (pct, is_log) = compute_goal_progress(
            GoalKind::Numeric,
            Some(GoalDirection::Lower),
            Some(2.4),
            Some(1.35),
            Some(1.0),
            &[],
        );
        assert!(!is_log);
        assert_eq!(pct, Some(75));

        let (pct_hi, is_log_hi) = compute_goal_progress(
            GoalKind::Numeric,
            Some(GoalDirection::Higher),
            Some(10.0),
            Some(18.0),
            Some(20.0),
            &[],
        );
        assert!(!is_log_hi);
        assert_eq!(pct_hi, Some(80));

        // Regressions clamp at 0; overshoot clamps at 100.
        assert_eq!(
            compute_goal_progress(
                GoalKind::Numeric,
                Some(GoalDirection::Lower),
                Some(100.0),
                Some(150.0),
                Some(50.0),
                &[],
            )
            .0,
            Some(0)
        );
        assert_eq!(
            compute_goal_progress(
                GoalKind::Numeric,
                Some(GoalDirection::Lower),
                Some(100.0),
                Some(20.0),
                Some(50.0),
                &[],
            )
            .0,
            Some(100)
        );
    }

    #[test]
    fn checklist_progress_computes_rounded_ratio() {
        let items = vec![
            GoalChecklistItem {
                id: "1".into(),
                text: "a".into(),
                done: true,
                proof: None,
            },
            GoalChecklistItem {
                id: "2".into(),
                text: "b".into(),
                done: false,
                proof: None,
            },
            GoalChecklistItem {
                id: "3".into(),
                text: "c".into(),
                done: false,
                proof: None,
            },
        ];
        assert_eq!(
            compute_goal_progress(GoalKind::Checklist, None, None, None, None, &items),
            (Some(33), false)
        );
        assert_eq!(
            compute_goal_progress(GoalKind::Checklist, None, None, None, None, &[]),
            (None, false)
        );
    }

    #[test]
    fn numeric_bounds_reject_non_finite_and_wrong_direction() {
        assert!(
            validate_numeric_bounds(Some(GoalDirection::Lower), Some(f64::NAN), Some(1.0)).is_err()
        );
        assert!(
            validate_numeric_bounds(Some(GoalDirection::Lower), Some(10.0), Some(10.0)).is_err()
        );
        assert!(
            validate_numeric_bounds(Some(GoalDirection::Lower), Some(10.0), Some(20.0)).is_err()
        );
        assert!(
            validate_numeric_bounds(Some(GoalDirection::Higher), Some(20.0), Some(10.0)).is_err()
        );
        assert!(
            validate_numeric_bounds(Some(GoalDirection::Lower), Some(20.0), Some(10.0)).is_ok()
        );
    }

    fn draft_checklist_goal(items: Vec<GoalChecklistItem>) -> Goal {
        Goal {
            id: "goal-draft".into(),
            project_slug: "bridge".into(),
            title: "Draft checklist".into(),
            statement: String::new(),
            kind: GoalKind::Checklist,
            status: GoalStatus::Draft,
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            current_value: None,
            target_value: None,
            checklist: items,
            daily_turn_budget: DEFAULT_GOAL_DAILY_TURN_BUDGET,
            checkin_cadence: GoalCheckinCadence::Manual,
            stop_after_flat_checkins: DEFAULT_STOP_AFTER_FLAT_CHECKINS,
            thread_id: None,
            autonomy: GoalAutonomy::default(),
            paused_reason: None,
            paused_at: None,
            steering_focus: None,
            turns_used_today: 0,
            turns_by_agent: BTreeMap::new(),
            created_by: "agent".into(),
            created_at: String::new(),
            updated_at: String::new(),
            progress_pct: Some(50),
            uses_log_scale: false,
            links: Vec::new(),
        }
    }

    #[test]
    fn draft_checklist_blocks_tampering_with_admin_ticked_items() {
        let done_a = GoalChecklistItem {
            id: "a".into(),
            text: "Admin verified".into(),
            done: true,
            proof: Some("abc123".into()),
        };
        let todo_b = GoalChecklistItem {
            id: "b".into(),
            text: "Pending step".into(),
            done: false,
            proof: None,
        };
        let goal = draft_checklist_goal(vec![done_a.clone(), todo_b.clone()]);
        let patch_with = |items: Vec<GoalChecklistItem>| UpdateGoal {
            checklist: Some(items),
            ..Default::default()
        };

        // Unticking, removing, editing, duplicating with done=false, ticking, or adding done items are refused.
        let forbidden_cases = [
            vec![
                GoalChecklistItem {
                    done: false,
                    ..done_a.clone()
                },
                todo_b.clone(),
            ],
            vec![todo_b.clone()],
            Vec::new(),
            vec![
                GoalChecklistItem {
                    text: "Edited".into(),
                    ..done_a.clone()
                },
                todo_b.clone(),
            ],
            vec![
                GoalChecklistItem {
                    proof: Some("different".into()),
                    ..done_a.clone()
                },
                todo_b.clone(),
            ],
            vec![
                GoalChecklistItem {
                    proof: None,
                    ..done_a.clone()
                },
                todo_b.clone(),
            ],
            vec![
                done_a.clone(),
                GoalChecklistItem {
                    done: false,
                    ..done_a.clone()
                },
            ],
            vec![
                done_a.clone(),
                GoalChecklistItem {
                    done: true,
                    ..todo_b.clone()
                },
            ],
            vec![
                done_a.clone(),
                todo_b,
                GoalChecklistItem {
                    id: "c".into(),
                    text: "New done".into(),
                    done: true,
                    proof: None,
                },
            ],
            vec![
                done_a,
                GoalChecklistItem {
                    id: String::new(),
                    text: "New empty id done".into(),
                    done: true,
                    proof: None,
                },
            ],
        ];
        for items in forbidden_cases {
            assert!(matches!(
                authorize_goal_update(false, &goal, &patch_with(items)),
                Err(BridgeError::Forbidden)
            ));
        }
    }

    #[test]
    fn draft_checklist_allows_unticked_edits_and_normalization_matches_store() {
        let done_a = GoalChecklistItem {
            id: "a".into(),
            text: "Admin verified".into(),
            done: true,
            proof: Some("abc123".into()),
        };
        let todo_b = GoalChecklistItem {
            id: "b".into(),
            text: "Pending step".into(),
            done: false,
            proof: None,
        };
        let goal = draft_checklist_goal(vec![done_a.clone(), todo_b.clone()]);
        let patch_with = |items: Vec<GoalChecklistItem>| UpdateGoal {
            checklist: Some(items),
            ..Default::default()
        };

        // Editing, reordering, adding, or removing unticked items succeeds when done_a stays unchanged.
        assert!(
            authorize_goal_update(
                false,
                &goal,
                &patch_with(vec![
                    GoalChecklistItem {
                        id: "b".into(),
                        text: "Refined pending step".into(),
                        done: false,
                        proof: Some("notes".into()),
                    },
                    done_a.clone(),
                    GoalChecklistItem {
                        id: "c".into(),
                        text: "New pending step".into(),
                        done: false,
                        proof: None,
                    },
                ]),
            )
            .is_ok()
        );
        assert!(authorize_goal_update(false, &goal, &patch_with(vec![done_a.clone()])).is_ok());
        // Blank/whitespace normalization matches store behavior (trimmed id/text/proof).
        let goal_no_proof = draft_checklist_goal(vec![GoalChecklistItem {
            proof: None,
            ..done_a.clone()
        }]);
        assert!(
            authorize_goal_update(
                false,
                &goal_no_proof,
                &patch_with(vec![GoalChecklistItem {
                    id: " a ".into(),
                    text: " Admin verified ".into(),
                    done: true,
                    proof: Some("   ".into()),
                }]),
            )
            .is_ok()
        );
        assert!(matches!(
            authorize_goal_update(
                false,
                &goal_no_proof,
                &patch_with(vec![GoalChecklistItem {
                    proof: Some("added".into()),
                    ..done_a.clone()
                }]),
            ),
            Err(BridgeError::Forbidden)
        ));
        // Admins may still untick or remove ticked items on drafts.
        assert!(authorize_goal_update(true, &goal, &patch_with(vec![todo_b])).is_ok());
    }

    #[test]
    fn goal_enums_serde_matches_as_str_and_accepts_every6h_alias() {
        fn assert_roundtrip<T>(variants: &[T], as_str: fn(T) -> &'static str)
        where
            T: Copy
                + std::fmt::Debug
                + PartialEq
                + serde::Serialize
                + for<'de> serde::Deserialize<'de>,
        {
            for &variant in variants {
                let expected = serde_json::Value::String(as_str(variant).to_string());
                let serialized = serde_json::to_value(variant).expect("serialize variant");
                assert_eq!(serialized, expected, "serde mismatch for {variant:?}");
                let decoded: T =
                    serde_json::from_value(expected).expect("deserialize variant from as_str");
                assert_eq!(decoded, variant);
            }
        }

        assert_roundtrip(&[GoalKind::Numeric, GoalKind::Checklist], GoalKind::as_str);
        assert_roundtrip(
            &[GoalDirection::Lower, GoalDirection::Higher],
            GoalDirection::as_str,
        );
        assert_roundtrip(
            &[
                GoalStatus::Draft,
                GoalStatus::Active,
                GoalStatus::Met,
                GoalStatus::Stalled,
                GoalStatus::Paused,
                GoalStatus::Archived,
            ],
            GoalStatus::as_str,
        );
        assert_roundtrip(
            &[
                GoalLinkKind::Milestone,
                GoalLinkKind::Item,
                GoalLinkKind::Thread,
            ],
            GoalLinkKind::as_str,
        );
        assert_roundtrip(
            &[
                GoalEvidenceSource::HubMeasured,
                GoalEvidenceSource::Hypothesis,
                GoalEvidenceSource::Checklist,
            ],
            GoalEvidenceSource::as_str,
        );
        assert_roundtrip(
            &[
                GoalCheckinCadence::Manual,
                GoalCheckinCadence::Every6h,
                GoalCheckinCadence::Daily,
                GoalCheckinCadence::OnMerge,
            ],
            GoalCheckinCadence::as_str,
        );

        // Legacy serde wire spelling still deserializes cleanly.
        let legacy: GoalCheckinCadence =
            serde_json::from_str("\"every6h\"").expect("every6h alias");
        assert_eq!(legacy, GoalCheckinCadence::Every6h);

        assert_roundtrip(
            &[
                GoalAutonomyLevel::Advise,
                GoalAutonomyLevel::PlanAndBuild,
                GoalAutonomyLevel::FullAuto,
            ],
            GoalAutonomyLevel::as_str,
        );
        assert_roundtrip(
            &[
                GoalCrewRole::Lead,
                GoalCrewRole::Builder,
                GoalCrewRole::Critic,
                GoalCrewRole::Researcher,
                GoalCrewRole::General,
            ],
            GoalCrewRole::as_str,
        );
    }

    #[test]
    fn goal_autonomy_patch_syncs_levels_and_legacy_agent_edits() {
        let base = GoalAutonomy::default();
        assert_eq!(base.autonomy_level, GoalAutonomyLevel::PlanAndBuild);
        assert!(base.agent_edits);
        assert!(!base.auto_drive && !base.auto_merge && !base.auto_resume_daily);
        assert_eq!(base.max_concurrent_tasks, 2);

        let full = apply_goal_autonomy_patch(
            &base,
            &UpdateGoalAutonomy {
                autonomy_level: Some(GoalAutonomyLevel::FullAuto),
                max_concurrent_tasks: Some(4),
                ..Default::default()
            },
        )
        .expect("full auto");
        assert_eq!(full.autonomy_level, GoalAutonomyLevel::FullAuto);
        assert!(full.agent_edits && full.auto_drive && full.auto_merge && full.auto_resume_daily);
        assert_eq!(full.max_concurrent_tasks, 4);

        // Advise disables agent_edits and auto_drive.
        let advised = apply_goal_autonomy_patch(
            &full,
            &UpdateGoalAutonomy {
                autonomy_level: Some(GoalAutonomyLevel::Advise),
                ..Default::default()
            },
        )
        .expect("advise");
        assert_eq!(advised.autonomy_level, GoalAutonomyLevel::Advise);
        assert!(!advised.agent_edits && !advised.auto_drive);

        // Legacy agent_edits = true promotes Advise -> PlanAndBuild.
        let promoted = apply_goal_autonomy_patch(
            &advised,
            &UpdateGoalAutonomy {
                agent_edits: Some(true),
                ..Default::default()
            },
        )
        .expect("promote");
        assert_eq!(promoted.autonomy_level, GoalAutonomyLevel::PlanAndBuild);
        assert!(promoted.agent_edits);

        // Legacy agent_edits = false demotes back to Advise and clears auto_drive.
        let active_drive = GoalAutonomy {
            auto_drive: true,
            ..promoted
        };
        let demoted = apply_goal_autonomy_patch(
            &active_drive,
            &UpdateGoalAutonomy {
                agent_edits: Some(false),
                ..Default::default()
            },
        )
        .expect("demote");
        assert_eq!(demoted.autonomy_level, GoalAutonomyLevel::Advise);
        assert!(!demoted.agent_edits && !demoted.auto_drive);
    }

    #[test]
    fn goal_autonomy_patch_validates_bounds_and_deduplicates_crew() {
        let base = GoalAutonomy::default();
        let patched = apply_goal_autonomy_patch(
            &base,
            &UpdateGoalAutonomy {
                crew: Some(vec![
                    GoalCrewMember {
                        agent_id: " Agent-A ".into(),
                        role: GoalCrewRole::Lead,
                    },
                    GoalCrewMember {
                        agent_id: "agent-a".into(),
                        role: GoalCrewRole::Critic,
                    },
                    GoalCrewMember {
                        agent_id: "agent-b".into(),
                        role: GoalCrewRole::Builder,
                    },
                ]),
                ..Default::default()
            },
        )
        .expect("crew dedup");
        assert_eq!(patched.crew.len(), 2);
        assert_eq!(patched.crew[0].agent_id, "Agent-A");
        assert_eq!(patched.crew[0].role, GoalCrewRole::Lead);

        for bad_tasks in [0, 9] {
            assert!(
                apply_goal_autonomy_patch(
                    &base,
                    &UpdateGoalAutonomy {
                        max_concurrent_tasks: Some(bad_tasks),
                        ..Default::default()
                    },
                )
                .is_err()
            );
        }
        assert!(
            apply_goal_autonomy_patch(
                &base,
                &UpdateGoalAutonomy {
                    autonomy_level: Some(GoalAutonomyLevel::Advise),
                    agent_edits: Some(true),
                    ..Default::default()
                },
            )
            .is_err()
        );
        let too_many = (0..=MAX_GOAL_CREW_MEMBERS)
            .map(|i| GoalCrewMember {
                agent_id: format!("agent-{i}"),
                role: GoalCrewRole::General,
            })
            .collect();
        assert!(normalize_goal_crew(too_many).is_err());
    }

    #[test]
    fn authorize_goal_update_steering_focus_is_admin_only_in_all_statuses() {
        for status in [
            GoalStatus::Draft,
            GoalStatus::Active,
            GoalStatus::Paused,
            GoalStatus::Stalled,
        ] {
            let mut goal = draft_checklist_goal(Vec::new());
            goal.status = status;

            let set_patch = UpdateGoal {
                steering_focus: Some("Prioritize cache hit rate".into()),
                ..Default::default()
            };
            let clear_patch = UpdateGoal {
                clear_steering_focus: true,
                ..Default::default()
            };

            assert!(
                authorize_goal_update(true, &goal, &set_patch).is_ok(),
                "admin should edit steering_focus in status {status}"
            );
            assert!(
                authorize_goal_update(true, &goal, &clear_patch).is_ok(),
                "admin should clear steering_focus in status {status}"
            );
            assert!(
                matches!(
                    authorize_goal_update(false, &goal, &set_patch),
                    Err(BridgeError::Forbidden)
                ),
                "non-admin must not set steering_focus in status {status}"
            );
            assert!(
                matches!(
                    authorize_goal_update(false, &goal, &clear_patch),
                    Err(BridgeError::Forbidden)
                ),
                "non-admin must not clear steering_focus in status {status}"
            );
        }
    }
}
