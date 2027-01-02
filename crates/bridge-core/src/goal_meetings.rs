//! Repeatable multi-agent Goal Meetings, qualitative checklist step sign-off submissions, and
//! structured Goal Experiments.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{BridgeError, BridgeResult};
use crate::goal::{Goal, GoalCrewMember, normalize_goal_crew};
use crate::masking::MaskCredentials;

/// Reserved `external_ref` prefix for hub-posted autonomous goal planning wakeups (write-enabled).
pub const GOAL_PLAN_EXTERNAL_REF_PREFIX: &str = "goal-plan:";
/// Reserved `external_ref` prefix for multi-agent meeting discussion turns (strictly read-only).
pub const GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX: &str = "goal-meeting-discuss:";
/// Reserved `external_ref` prefix for the Scribe Commit turn at the end of a meeting (write-enabled).
pub const GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX: &str = "goal-meeting-commit:";
/// Reserved `external_ref` prefix for hub-posted meeting recap cards on the goal tracking thread.
pub const GOAL_MEETING_RECAP_EXTERNAL_REF_PREFIX: &str = "goal-meeting-recap:";
/// Reserved `external_ref` prefix for hub-posted meeting watchdog/cancellation notes.
pub const GOAL_MEETING_NOTE_EXTERNAL_REF_PREFIX: &str = "goal-meeting-note:";
/// Reserved `external_ref` prefix for hub-posted UTC daily budget auto-resume notes.
pub const GOAL_AUTO_RESUME_EXTERNAL_REF_PREFIX: &str = "goal-auto-resume:";
/// Reserved `external_ref` prefix for human iteration feedback on a checklist step submission.
pub const GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX: &str = "goal-step-feedback:";
/// Reserved `external_ref` prefix for hub-posted qualitative step verification check wakeups.
pub const GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX: &str = "goal-step-check:";
/// Reserved `external_ref` prefix for hub-posted goal unblock huddle wakeups.
pub const GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX: &str = "goal-unblock:";
/// Forum thread tag marking dedicated multi-agent Goal Meeting transcript threads.
pub const THREAD_TAG_GOAL_MEETING: &str = "goal-meeting";
/// `ApprovalRequest.action_kind` for human sign-off Decision cards on qualitative checklist steps.
pub const GOAL_STEP_SIGNOFF_ACTION_KIND: &str = "goal_step_signoff";
/// Target prefix on `goal_step_signoff` Decision cards: `goal-step:<goal_id>:<checklist_item_id>`.
pub const GOAL_STEP_SIGNOFF_TARGET_PREFIX: &str = "goal-step:";
/// Option label approving and checking off a submitted qualitative checklist step.
pub const GOAL_STEP_SIGNOFF_APPROVE_OPTION: &str = "Verify & check off";
/// Option label keeping a checklist step open and asking the agent to iterate.
pub const GOAL_STEP_SIGNOFF_ITERATE_OPTION: &str = "Request iteration";
/// Option label deferring a submitted checklist step for later review.
pub const GOAL_STEP_SIGNOFF_DEFER_OPTION: &str = "Defer for now";

/// Minimum scheduled interval between repeatable interval meetings (1 hour).
pub const MIN_GOAL_MEETING_INTERVAL_MINS: u32 = 60;
/// Maximum scheduled interval between repeatable interval meetings (7 days).
pub const MAX_GOAL_MEETING_INTERVAL_MINS: u32 = 10_080;
/// Minimum discussion rounds per meeting.
pub const MIN_GOAL_MEETING_DISCUSSION_ROUNDS: u8 = 1;
/// Maximum discussion rounds per meeting.
pub const MAX_GOAL_MEETING_DISCUSSION_ROUNDS: u8 = 3;
/// Default discussion rounds per meeting.
pub const DEFAULT_GOAL_MEETING_DISCUSSION_ROUNDS: u8 = 2;
/// Minimum total turn cap per meeting.
pub const MIN_GOAL_MEETING_MAX_TURNS: u32 = 2;
/// Maximum total turn cap per meeting.
pub const MAX_GOAL_MEETING_MAX_TURNS: u32 = 20;
/// Default total turn cap per meeting.
pub const DEFAULT_GOAL_MEETING_MAX_TURNS: u32 = 8;
/// Maximum meeting title length (characters).
pub const MAX_GOAL_MEETING_TITLE_CHARS: usize = 160;
/// Maximum meeting agenda prompt length (characters).
pub const MAX_GOAL_MEETING_AGENDA_CHARS: usize = 4_000;
/// Maximum meeting configs stored per goal.
pub const MAX_GOAL_MEETING_CONFIGS_PER_GOAL: usize = 20;
/// Default meeting runs returned per list query.
pub const DEFAULT_GOAL_MEETINGS_LIMIT: usize = 50;
/// Maximum meeting runs returned per list query.
pub const MAX_GOAL_MEETINGS_LIMIT: usize = 200;
/// Maximum characters per step submission summary.
pub const MAX_GOAL_STEP_SUMMARY_CHARS: usize = 2_000;
/// Maximum characters per step submission proof text.
pub const MAX_GOAL_STEP_PROOF_CHARS: usize = 2_000;
/// Maximum attachment IDs per step submission or experiment.
pub const MAX_GOAL_ATTACHMENT_IDS: usize = 20;
/// Maximum linked item IDs per step submission.
pub const MAX_GOAL_STEP_ITEM_IDS: usize = 20;
/// Maximum characters per experiment title.
pub const MAX_GOAL_EXPERIMENT_TITLE_CHARS: usize = 200;
/// Maximum characters per experiment hypothesis.
pub const MAX_GOAL_EXPERIMENT_HYPOTHESIS_CHARS: usize = 4_000;
/// Maximum characters per experiment outcome notes.
pub const MAX_GOAL_EXPERIMENT_NOTES_CHARS: usize = 4_000;
/// Default experiments returned per list query.
pub const DEFAULT_GOAL_EXPERIMENTS_LIMIT: usize = 100;
/// Maximum experiments returned per list query.
pub const MAX_GOAL_EXPERIMENTS_LIMIT: usize = 200;

macro_rules! impl_meeting_str_enum {
    ($ty:ty, $label:literal, [ $( $variant:ident => $str:literal ),+ $(,)? ]) => {
        impl $ty {
            /// Canonical `snake_case` wire and storage representation.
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

/// Canonical `ApprovalRequest.target` for a qualitative checklist step sign-off Decision card.
#[must_use]
pub fn goal_step_signoff_target(goal_id: &str, checklist_item_id: &str) -> String {
    format!(
        "{GOAL_STEP_SIGNOFF_TARGET_PREFIX}{}:{}",
        goal_id.trim(),
        checklist_item_id.trim()
    )
}

/// How a repeatable [`GoalMeetingConfig`] is scheduled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalMeetingScheduleKind {
    /// Fires periodically every `interval_mins` while the goal is active.
    Interval,
    /// Fires when the goal has zero open linked work items remaining.
    OnQueueEmpty,
    /// Fires after a work item linked to the goal (or its milestones) merges.
    OnMerge,
    /// Only started on demand by an operator.
    #[default]
    Manual,
}

impl_meeting_str_enum!(GoalMeetingScheduleKind, "goal meeting schedule kind", [
    Interval => "interval",
    OnQueueEmpty => "on_queue_empty",
    OnMerge => "on_merge",
    Manual => "manual",
]);

/// Where turn-by-turn meeting discussion messages are posted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalMeetingPostMode {
    /// Dedicated meeting thread (`tags: ["goal", "goal-meeting"]`) plus a Recap card in the goal's
    /// tracking thread.
    #[default]
    LinkedThreadWithRecap,
    /// Inline inside the goal's main tracking thread.
    GoalThreadInline,
}

impl_meeting_str_enum!(GoalMeetingPostMode, "goal meeting post mode", [
    LinkedThreadWithRecap => "linked_thread_with_recap",
    GoalThreadInline => "goal_thread_inline",
]);

/// What triggered an individual [`GoalMeeting`] run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalMeetingTriggerKind {
    /// Periodic interval schedule.
    Schedule,
    /// Linked work queue emptied.
    OnQueueEmpty,
    /// Linked PR/item merged.
    OnMerge,
    /// Goal activated with no linked work yet.
    Activate,
    /// Operator clicked "Start Meeting Now".
    Manual,
}

impl_meeting_str_enum!(GoalMeetingTriggerKind, "goal meeting trigger kind", [
    Schedule => "schedule",
    OnQueueEmpty => "on_queue_empty",
    OnMerge => "on_merge",
    Activate => "activate",
    Manual => "manual",
]);

/// Lifecycle state of a [`GoalMeeting`] run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalMeetingStatus {
    /// Sequential read-only discussion rounds (`goal-meeting-discuss:`).
    Discussing,
    /// Final write-enabled Scribe Commit turn (`goal-meeting-commit:`).
    Committing,
    /// Meeting finished and recap recorded.
    Completed,
    /// Cancelled before completion.
    Cancelled,
    /// Terminated with an error.
    Failed,
}

impl GoalMeetingStatus {
    /// Returns `true` when the meeting is still actively progressing.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Discussing | Self::Committing)
    }
}

impl_meeting_str_enum!(GoalMeetingStatus, "goal meeting status", [
    Discussing => "discussing",
    Committing => "committing",
    Completed => "completed",
    Cancelled => "cancelled",
    Failed => "failed",
]);

const fn default_true() -> bool {
    true
}

const fn default_discussion_rounds() -> u8 {
    DEFAULT_GOAL_MEETING_DISCUSSION_ROUNDS
}

const fn default_max_turns() -> u32 {
    DEFAULT_GOAL_MEETING_MAX_TURNS
}

/// Persistent repeatable meeting template configured on a [`Goal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalMeetingConfig {
    /// Unique config UUID.
    pub id: String,
    /// Owning goal ID.
    pub goal_id: String,
    /// Human-readable meeting title (e.g. `"Crew Strategy Sync"`).
    pub title: String,
    /// Whether automatic triggers are enabled.
    pub enabled: bool,
    /// Trigger schedule kind.
    pub schedule_kind: GoalMeetingScheduleKind,
    /// Interval in minutes (`60..=10080`) when `schedule_kind == Interval`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_mins: Option<u32>,
    /// Ordered participants with roles (empty inherits the goal crew / project agents).
    #[serde(default)]
    pub participants: Vec<GoalCrewMember>,
    /// Optional designated Scribe agent handle for the Commit turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scribe_agent_id: Option<String>,
    /// Agenda instructions injected into the opening meeting prompt.
    #[serde(default)]
    pub agenda_prompt: String,
    /// Number of sequential read-only discussion rounds (`1..=3`).
    pub discussion_rounds: u8,
    /// Hard upper bound on total turns across discussion + commit (`2..=20`).
    pub max_turns: u32,
    /// Whether the final Scribe Commit turn may mutate board items/milestones/links.
    pub allow_actions: bool,
    /// Dedicated thread + recap vs inline in the goal's tracking thread.
    pub post_mode: GoalMeetingPostMode,
    /// RFC 3339 UTC timestamp when this config last started a meeting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last update timestamp.
    pub updated_at: String,
}

/// Input DTO for creating or updating a [`GoalMeetingConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertGoalMeetingConfig {
    /// Existing config ID when updating; `None` inserts a new config.
    #[serde(default)]
    pub id: Option<String>,
    /// Owning goal ID.
    pub goal_id: String,
    /// Meeting title (`1..=160` characters).
    pub title: String,
    /// Whether automatic triggers are enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Trigger schedule kind.
    #[serde(default)]
    pub schedule_kind: GoalMeetingScheduleKind,
    /// Interval in minutes (`60..=10080`; required when `schedule_kind == Interval`).
    #[serde(default)]
    pub interval_mins: Option<u32>,
    /// Ordered participant list (deduplicated case-insensitively, max 16).
    #[serde(default)]
    pub participants: Vec<GoalCrewMember>,
    /// Optional designated Scribe agent handle.
    #[serde(default)]
    pub scribe_agent_id: Option<String>,
    /// Agenda instructions (`0..=4000` characters).
    #[serde(default)]
    pub agenda_prompt: String,
    /// Sequential discussion rounds (`1..=3`).
    #[serde(default = "default_discussion_rounds")]
    pub discussion_rounds: u8,
    /// Total turn cap (`2..=20`).
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    /// Whether the Scribe Commit turn may execute mutating board actions.
    #[serde(default = "default_true")]
    pub allow_actions: bool,
    /// Where discussion turns are posted.
    #[serde(default)]
    pub post_mode: GoalMeetingPostMode,
}

/// Validated meeting configuration fields ready for storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedGoalMeetingConfig {
    /// Optional existing config ID.
    pub id: Option<String>,
    /// Trimmed goal ID.
    pub goal_id: String,
    /// Trimmed bounded title.
    pub title: String,
    /// Whether triggers are enabled.
    pub enabled: bool,
    /// Schedule kind.
    pub schedule_kind: GoalMeetingScheduleKind,
    /// Validated interval in minutes (if provided).
    pub interval_mins: Option<u32>,
    /// Normalized participants.
    pub participants: Vec<GoalCrewMember>,
    /// Trimmed optional scribe handle.
    pub scribe_agent_id: Option<String>,
    /// Trimmed bounded agenda prompt.
    pub agenda_prompt: String,
    /// Validated discussion rounds (`1..=3`).
    pub discussion_rounds: u8,
    /// Validated max turns (`2..=20`).
    pub max_turns: u32,
    /// Whether Scribe actions are enabled.
    pub allow_actions: bool,
    /// Thread posting mode.
    pub post_mode: GoalMeetingPostMode,
}

/// Validates and normalizes an [`UpsertGoalMeetingConfig`] payload.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if any field is empty or out of bounds.
pub fn validate_goal_meeting_config(
    input: &UpsertGoalMeetingConfig,
) -> BridgeResult<ValidatedGoalMeetingConfig> {
    let goal_id = input.goal_id.trim();
    if goal_id.is_empty() {
        return Err(BridgeError::InvalidInput(
            "goal_id must not be empty".to_string(),
        ));
    }
    let title = validate_meeting_title(&input.title)?;
    let agenda_prompt = validate_meeting_agenda(&input.agenda_prompt)?;
    validate_meeting_bounds(input.discussion_rounds, input.max_turns)?;
    if let Some(mins) = input.interval_mins
        && !(MIN_GOAL_MEETING_INTERVAL_MINS..=MAX_GOAL_MEETING_INTERVAL_MINS).contains(&mins)
    {
        return Err(BridgeError::InvalidInput(format!(
            "interval_mins must be between {MIN_GOAL_MEETING_INTERVAL_MINS} and {MAX_GOAL_MEETING_INTERVAL_MINS}"
        )));
    }
    if input.schedule_kind == GoalMeetingScheduleKind::Interval && input.interval_mins.is_none() {
        return Err(BridgeError::InvalidInput(format!(
            "interval_mins ({MIN_GOAL_MEETING_INTERVAL_MINS}..={MAX_GOAL_MEETING_INTERVAL_MINS}) is required when schedule_kind is 'interval'"
        )));
    }
    let participants = normalize_goal_crew(input.participants.clone())?;
    let scribe_agent_id = clean_opt_handle("scribe_agent_id", input.scribe_agent_id.as_deref())?;
    let id = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    Ok(ValidatedGoalMeetingConfig {
        id,
        goal_id: goal_id.to_string(),
        title,
        enabled: input.enabled,
        schedule_kind: input.schedule_kind,
        interval_mins: input.interval_mins,
        participants,
        scribe_agent_id,
        agenda_prompt,
        discussion_rounds: input.discussion_rounds,
        max_turns: input.max_turns,
        allow_actions: input.allow_actions,
        post_mode: input.post_mode,
    })
}

/// Validates a meeting title (`1..=160` characters).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if empty or too long.
pub fn validate_meeting_title(raw: &str) -> BridgeResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(
            "meeting title must not be empty".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_GOAL_MEETING_TITLE_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "meeting title exceeds {MAX_GOAL_MEETING_TITLE_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validates a meeting agenda prompt (`0..=4000` characters).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if too long.
pub fn validate_meeting_agenda(raw: &str) -> BridgeResult<String> {
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_GOAL_MEETING_AGENDA_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "agenda_prompt exceeds {MAX_GOAL_MEETING_AGENDA_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validates meeting `discussion_rounds` (`1..=3`) and `max_turns` (`2..=20`).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if either bound is violated.
pub fn validate_meeting_bounds(discussion_rounds: u8, max_turns: u32) -> BridgeResult<()> {
    if !(MIN_GOAL_MEETING_DISCUSSION_ROUNDS..=MAX_GOAL_MEETING_DISCUSSION_ROUNDS)
        .contains(&discussion_rounds)
    {
        return Err(BridgeError::InvalidInput(format!(
            "discussion_rounds must be between {MIN_GOAL_MEETING_DISCUSSION_ROUNDS} and {MAX_GOAL_MEETING_DISCUSSION_ROUNDS}"
        )));
    }
    if !(MIN_GOAL_MEETING_MAX_TURNS..=MAX_GOAL_MEETING_MAX_TURNS).contains(&max_turns) {
        return Err(BridgeError::InvalidInput(format!(
            "max_turns must be between {MIN_GOAL_MEETING_MAX_TURNS} and {MAX_GOAL_MEETING_MAX_TURNS}"
        )));
    }
    Ok(())
}

fn clean_opt_handle(field: &str, raw: Option<&str>) -> BridgeResult<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > 128 {
        return Err(BridgeError::InvalidInput(format!(
            "{field} exceeds 128 characters"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

/// Structured recap produced at the end of a [`GoalMeeting`] and posted to the Goal tracking thread.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalMeetingRecap {
    /// Concise synthesis of the meeting outcome.
    #[serde(default)]
    pub summary: String,
    /// Concrete decisions agreed upon.
    #[serde(default)]
    pub decisions: Vec<String>,
    /// Tasks or milestones created/updated by the Scribe.
    #[serde(default)]
    pub tasks_created: Vec<String>,
    /// Active blockers surfaced during discussion.
    #[serde(default)]
    pub blockers: Vec<String>,
    /// Experiments proposed or queued.
    #[serde(default)]
    pub experiments_proposed: Vec<String>,
    /// Items requiring human operator input or approval.
    #[serde(default)]
    pub needs_human: Vec<String>,
}

/// Persistent execution record for one multi-agent Goal Meeting run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalMeeting {
    /// Unique meeting run UUID.
    pub id: String,
    /// Owning goal ID.
    pub goal_id: String,
    /// Optional originating [`GoalMeetingConfig`] ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_id: Option<String>,
    /// Owning project slug.
    pub project_slug: String,
    /// Meeting title snapshot.
    pub title: String,
    /// What initiated this run.
    pub trigger_kind: GoalMeetingTriggerKind,
    /// Stable idempotency key per `(goal_id, trigger_ref)`.
    pub trigger_ref: String,
    /// Lifecycle state.
    pub status: GoalMeetingStatus,
    /// Where discussion turns are posted.
    pub post_mode: GoalMeetingPostMode,
    /// Dedicated transcript thread ID (or goal tracking thread ID when inline).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_thread_id: Option<String>,
    /// Message sequence of the recap card posted to the goal's main tracking thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recap_message_seq: Option<i64>,
    /// Snapshot of ordered participants.
    #[serde(default)]
    pub participants: Vec<GoalCrewMember>,
    /// Designated Scribe agent handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scribe_agent_id: Option<String>,
    /// Snapshot of agenda instructions.
    #[serde(default)]
    pub agenda_prompt: String,
    /// Whether Scribe Commit may mutate board state.
    pub allow_actions: bool,
    /// Configured discussion round count (`1..=3`).
    pub discussion_rounds: u8,
    /// Configured turn cap (`2..=20`).
    pub max_turns: u32,
    /// Current 1-based discussion round.
    pub current_round: u8,
    /// Zero-based index of the current speaker within `participants`.
    pub speaker_index: u32,
    /// Total turns dispatched so far in this meeting.
    pub turns_taken: u32,
    /// Currently running `dispatch_runs.id`, if awaiting a turn completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run_id: Option<String>,
    /// Structured meeting recap once finalized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recap: Option<GoalMeetingRecap>,
    /// RFC 3339 UTC start timestamp.
    pub started_at: String,
    /// RFC 3339 UTC completion/cancellation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    /// Optional failure or cancellation note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Input DTO for starting a new [`GoalMeeting`] run (idempotent on `(goal_id, trigger_ref)`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateGoalMeeting {
    /// Owning goal ID.
    pub goal_id: String,
    /// Optional originating [`GoalMeetingConfig`] ID.
    #[serde(default)]
    pub config_id: Option<String>,
    /// Meeting title (`1..=160` characters).
    pub title: String,
    /// What initiated this run.
    pub trigger_kind: GoalMeetingTriggerKind,
    /// Stable idempotency key unique per goal.
    pub trigger_ref: String,
    /// Thread posting mode.
    #[serde(default)]
    pub post_mode: GoalMeetingPostMode,
    /// Optional pre-created transcript thread ID.
    #[serde(default)]
    pub transcript_thread_id: Option<String>,
    /// Ordered participant list.
    #[serde(default)]
    pub participants: Vec<GoalCrewMember>,
    /// Designated Scribe agent handle.
    #[serde(default)]
    pub scribe_agent_id: Option<String>,
    /// Agenda instructions.
    #[serde(default)]
    pub agenda_prompt: String,
    /// Whether Scribe Commit may mutate board state.
    #[serde(default = "default_true")]
    pub allow_actions: bool,
    /// Sequential discussion rounds (`1..=3`).
    #[serde(default = "default_discussion_rounds")]
    pub discussion_rounds: u8,
    /// Hard turn cap (`2..=20`).
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    /// When `true`, returns `Ok(None)` if the goal already has an active meeting.
    #[serde(default)]
    pub skip_if_active: bool,
}

/// Partial state-machine update applied to a [`GoalMeeting`] as turns progress.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvanceGoalMeeting {
    /// Next lifecycle state.
    #[serde(default)]
    pub status: Option<GoalMeetingStatus>,
    /// Attach transcript thread ID.
    #[serde(default)]
    pub transcript_thread_id: Option<String>,
    /// Attach recap message sequence number.
    #[serde(default)]
    pub recap_message_seq: Option<i64>,
    /// Updated 1-based round counter.
    #[serde(default)]
    pub current_round: Option<u8>,
    /// Updated 0-based speaker index.
    #[serde(default)]
    pub speaker_index: Option<u32>,
    /// Updated cumulative turns taken.
    #[serde(default)]
    pub turns_taken: Option<u32>,
    /// Set active `dispatch_runs.id`.
    #[serde(default)]
    pub active_run_id: Option<String>,
    /// Clear `active_run_id` back to `None`.
    #[serde(default)]
    pub clear_active_run_id: bool,
    /// Structured recap payload.
    #[serde(default)]
    pub recap: Option<GoalMeetingRecap>,
    /// Failure or cancellation note.
    #[serde(default)]
    pub error: Option<String>,
}

/// Review state of a qualitative checklist step submission.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStepSubmissionStatus {
    /// Awaiting human sign-off on the linked Decision card.
    #[default]
    PendingReview,
    /// Human chose "Verify & check off"; checklist item marked done.
    Approved,
    /// Human chose "Request iteration"; step remains open with feedback.
    ChangesRequested,
    /// Human chose "Defer for now" or card expired/superseded.
    Deferred,
}

impl_meeting_str_enum!(GoalStepSubmissionStatus, "goal step submission status", [
    PendingReview => "pending_review",
    Approved => "approved",
    ChangesRequested => "changes_requested",
    Deferred => "deferred",
]);

/// Agent-to-human verification submission for one qualitative checklist step on a [`Goal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalStepSubmission {
    /// Unique submission UUID.
    pub id: String,
    /// Owning goal ID.
    pub goal_id: String,
    /// Target checklist item ID on the goal.
    pub checklist_item_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Agent or human handle submitting the step.
    pub submitted_by: String,
    /// Concise summary of what was accomplished and verified.
    pub summary: String,
    /// Optional commit SHA, test command output, or proof link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
    /// Optional same-project attachment IDs (screenshots, recordings, logs).
    #[serde(default)]
    pub attachment_ids: Vec<String>,
    /// Optional same-project work item IDs backing this step.
    #[serde(default)]
    pub item_ids: Vec<String>,
    /// Linked `goal_step_signoff` Decision card ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    /// Current review status.
    pub status: GoalStepSubmissionStatus,
    /// Optional feedback captured from the human reviewer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_notes: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC decision timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
}

/// Input DTO for submitting a qualitative checklist step for human sign-off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitGoalStep {
    /// Owning goal ID.
    pub goal_id: String,
    /// Target checklist item ID (must exist and not already be `done`).
    pub checklist_item_id: String,
    /// Submitting actor handle.
    pub submitted_by: String,
    /// Concise verification summary (`1..=2000` characters).
    pub summary: String,
    /// Optional proof string (commit SHA, test output, link).
    #[serde(default)]
    pub proof: Option<String>,
    /// Optional same-project attachment IDs.
    #[serde(default)]
    pub attachment_ids: Vec<String>,
    /// Optional same-project work item IDs.
    #[serde(default)]
    pub item_ids: Vec<String>,
}

/// Atomic reconciliation outcome returned when a `goal_step_signoff` Decision card is decided.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalStepDecisionOutcome {
    /// Updated step submission row.
    pub submission: GoalStepSubmission,
    /// Freshly loaded goal (with checklist & progress updated when approved).
    pub goal: Goal,
    /// `true` when approving this step completed every checklist item on the goal.
    pub target_met: bool,
}

/// Lifecycle state of a structured [`GoalExperiment`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalExperimentStatus {
    /// Hypothesis recorded, not yet executed.
    #[default]
    Proposed,
    /// Experiment currently running on a branch or work item.
    Running,
    /// Experiment succeeded and its change/finding was kept.
    Kept,
    /// Experiment failed or regressed and was discarded.
    Discarded,
    /// Results were ambiguous or noisy.
    Inconclusive,
}

impl_meeting_str_enum!(GoalExperimentStatus, "goal experiment status", [
    Proposed => "proposed",
    Running => "running",
    Kept => "kept",
    Discarded => "discarded",
    Inconclusive => "inconclusive",
]);

/// Structured experiment tracked under a [`Goal`] so kept/discarded hypotheses persist across rounds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalExperiment {
    /// Unique experiment UUID.
    pub id: String,
    /// Owning goal ID.
    pub goal_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Concise experiment title.
    pub title: String,
    /// Expected impact or hypothesis being tested.
    #[serde(default)]
    pub hypothesis: String,
    /// Lifecycle state.
    pub status: GoalExperimentStatus,
    /// Optional git branch where the experiment ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Optional same-project work item ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// Optional GitHub PR number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    /// Optional baseline metric reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_value: Option<f64>,
    /// Optional observed result metric reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_value: Option<f64>,
    /// Server-computed `result_value - baseline_value` when both are finite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<f64>,
    /// Optional same-project attachment IDs (charts, profiles, logs).
    #[serde(default)]
    pub attachment_ids: Vec<String>,
    /// Observed outcome notes and lessons learned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_notes: Option<String>,
    /// Optional linked Project Memory ID captured from a kept/discarded experiment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_id: Option<String>,
    /// Actor handle that proposed the experiment.
    pub proposed_by: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last update timestamp.
    pub updated_at: String,
}

/// Input DTO for creating or updating a [`GoalExperiment`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpsertGoalExperiment {
    /// Existing experiment ID when updating; `None` inserts a new experiment.
    #[serde(default)]
    pub id: Option<String>,
    /// Owning goal ID.
    pub goal_id: String,
    /// Concise experiment title (`1..=200` characters).
    pub title: String,
    /// Expected impact or hypothesis (`0..=4000` characters).
    #[serde(default)]
    pub hypothesis: String,
    /// Experiment status.
    #[serde(default)]
    pub status: GoalExperimentStatus,
    /// Optional git branch name.
    #[serde(default)]
    pub branch: Option<String>,
    /// Optional same-project work item ID.
    #[serde(default)]
    pub item_id: Option<String>,
    /// Optional PR number.
    #[serde(default)]
    pub pr_number: Option<u64>,
    /// Optional baseline reading.
    #[serde(default)]
    pub baseline_value: Option<f64>,
    /// Optional observed result reading.
    #[serde(default)]
    pub result_value: Option<f64>,
    /// Optional same-project attachment IDs.
    #[serde(default)]
    pub attachment_ids: Vec<String>,
    /// Optional outcome notes (`0..=4000` characters).
    #[serde(default)]
    pub outcome_notes: Option<String>,
    /// Optional linked Project Memory ID.
    #[serde(default)]
    pub memory_id: Option<String>,
    /// Actor handle proposing/recording the experiment.
    pub proposed_by: String,
}

impl MaskCredentials for UpsertGoalMeetingConfig {
    fn mask_credentials(&mut self) {
        self.title.mask_credentials();
        self.agenda_prompt.mask_credentials();
    }
}

impl MaskCredentials for GoalMeetingRecap {
    fn mask_credentials(&mut self) {
        self.summary.mask_credentials();
        self.decisions.mask_credentials();
        self.tasks_created.mask_credentials();
        self.blockers.mask_credentials();
        self.experiments_proposed.mask_credentials();
        self.needs_human.mask_credentials();
    }
}

impl MaskCredentials for CreateGoalMeeting {
    fn mask_credentials(&mut self) {
        self.title.mask_credentials();
        self.agenda_prompt.mask_credentials();
    }
}

impl MaskCredentials for AdvanceGoalMeeting {
    fn mask_credentials(&mut self) {
        self.recap.mask_credentials();
        self.error.mask_credentials();
    }
}

impl MaskCredentials for SubmitGoalStep {
    fn mask_credentials(&mut self) {
        self.summary.mask_credentials();
        self.proof.mask_credentials();
    }

    fn recorded_under(&self) -> Option<&str> {
        Some(&self.submitted_by)
    }
}

impl MaskCredentials for UpsertGoalExperiment {
    fn mask_credentials(&mut self) {
        self.title.mask_credentials();
        self.hypothesis.mask_credentials();
        self.outcome_notes.mask_credentials();
    }

    fn recorded_under(&self) -> Option<&str> {
        Some(&self.proposed_by)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal::GoalCrewRole;

    #[test]
    fn meeting_enums_round_trip_serde_and_from_str() {
        fn assert_enum<T>(variants: &[T], as_str: fn(T) -> &'static str)
        where
            T: Copy
                + fmt::Debug
                + PartialEq
                + FromStr<Err = BridgeError>
                + Serialize
                + for<'de> Deserialize<'de>,
        {
            for &v in variants {
                let s = as_str(v);
                assert_eq!(s.parse::<T>().expect("from_str"), v);
                let json = serde_json::to_value(v).expect("serialize");
                assert_eq!(json, serde_json::Value::String(s.to_string()));
                let back: T = serde_json::from_value(json).expect("deserialize");
                assert_eq!(back, v);
            }
        }

        assert_enum(
            &[
                GoalMeetingScheduleKind::Interval,
                GoalMeetingScheduleKind::OnQueueEmpty,
                GoalMeetingScheduleKind::OnMerge,
                GoalMeetingScheduleKind::Manual,
            ],
            GoalMeetingScheduleKind::as_str,
        );
        assert_enum(
            &[
                GoalMeetingPostMode::LinkedThreadWithRecap,
                GoalMeetingPostMode::GoalThreadInline,
            ],
            GoalMeetingPostMode::as_str,
        );
        assert_enum(
            &[
                GoalMeetingTriggerKind::Schedule,
                GoalMeetingTriggerKind::OnQueueEmpty,
                GoalMeetingTriggerKind::OnMerge,
                GoalMeetingTriggerKind::Activate,
                GoalMeetingTriggerKind::Manual,
            ],
            GoalMeetingTriggerKind::as_str,
        );
        assert_enum(
            &[
                GoalMeetingStatus::Discussing,
                GoalMeetingStatus::Committing,
                GoalMeetingStatus::Completed,
                GoalMeetingStatus::Cancelled,
                GoalMeetingStatus::Failed,
            ],
            GoalMeetingStatus::as_str,
        );
        assert_enum(
            &[
                GoalStepSubmissionStatus::PendingReview,
                GoalStepSubmissionStatus::Approved,
                GoalStepSubmissionStatus::ChangesRequested,
                GoalStepSubmissionStatus::Deferred,
            ],
            GoalStepSubmissionStatus::as_str,
        );
        assert_enum(
            &[
                GoalExperimentStatus::Proposed,
                GoalExperimentStatus::Running,
                GoalExperimentStatus::Kept,
                GoalExperimentStatus::Discarded,
                GoalExperimentStatus::Inconclusive,
            ],
            GoalExperimentStatus::as_str,
        );
    }

    #[test]
    fn validate_goal_meeting_config_enforces_all_bounds() {
        let valid = UpsertGoalMeetingConfig {
            id: None,
            goal_id: "g-1".into(),
            title: "Crew Strategy Sync".into(),
            enabled: true,
            schedule_kind: GoalMeetingScheduleKind::Interval,
            interval_mins: Some(360),
            participants: vec![GoalCrewMember {
                agent_id: "agent-a".into(),
                role: GoalCrewRole::Lead,
            }],
            scribe_agent_id: Some("agent-a".into()),
            agenda_prompt: "Review blockers and plan next wave.".into(),
            discussion_rounds: 2,
            max_turns: 8,
            allow_actions: true,
            post_mode: GoalMeetingPostMode::LinkedThreadWithRecap,
        };
        assert!(validate_goal_meeting_config(&valid).is_ok());

        // Interval bounds: 60..=10080 and required for Interval schedule.
        for bad_interval in [None, Some(59), Some(10_081)] {
            let mut bad = valid.clone();
            bad.interval_mins = bad_interval;
            assert!(validate_goal_meeting_config(&bad).is_err());
        }
        // Discussion rounds: 1..=3.
        for bad_rounds in [0, 4] {
            let mut bad = valid.clone();
            bad.discussion_rounds = bad_rounds;
            assert!(validate_goal_meeting_config(&bad).is_err());
        }
        // Max turns: 2..=20.
        for bad_turns in [1, 21] {
            let mut bad = valid.clone();
            bad.max_turns = bad_turns;
            assert!(validate_goal_meeting_config(&bad).is_err());
        }
        // Title empty or > 160 chars.
        let mut empty_title = valid.clone();
        empty_title.title = "   ".into();
        assert!(validate_goal_meeting_config(&empty_title).is_err());
        let mut long_title = valid.clone();
        long_title.title = "x".repeat(MAX_GOAL_MEETING_TITLE_CHARS + 1);
        assert!(validate_goal_meeting_config(&long_title).is_err());
        // Agenda > 4000 chars.
        let mut long_agenda = valid;
        long_agenda.agenda_prompt = "a".repeat(MAX_GOAL_MEETING_AGENDA_CHARS + 1);
        assert!(validate_goal_meeting_config(&long_agenda).is_err());
    }
}
