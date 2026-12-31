//! The work queue: during a shift the hub hands ready tasks to agents, so work does not wait on a
//! message.

use serde::{Deserialize, Serialize};

/// Prefix for the messages that hand a task to an agent: `work-queue:<handout>`. Only the hub may
/// post it, because it can start an edit session.
pub const WORK_QUEUE_EXTERNAL_REF_PREFIX: &str = "work-queue:";

/// Prefix for synthetic `work_queue_handouts.shift_id` values created by milestone `auto_drive`.
pub const MILESTONE_AUTO_DRIVE_SHIFT_PREFIX: &str = "milestone:";

/// A task whose turn never happened is offered again up to this many returned attempts in a shift.
pub const MAX_WORK_QUEUE_RETURNS: i64 = 2;

/// Maximum finished attempts for a single task inside one long-lived `milestone:` auto-drive shift
/// before auto-drive stops re-handing it out (prevents unbounded retry loops).
pub const MAX_AUTO_DRIVE_FINISHED_ATTEMPTS: i64 = 4;

/// `ApprovalRequest.action_kind` for Needs You decision cards raised when an active `auto_drive`
/// milestone has only human-blocked checks remaining.
pub const MILESTONE_HUMAN_CHECK_ACTION_KIND: &str = "milestone_human_check";

/// Recommended option label on [`MILESTONE_HUMAN_CHECK_ACTION_KIND`] decision cards.
pub const MILESTONE_HUMAN_CHECK_RESUME_OPTION: &str = "Checked — resume auto-drive";

/// Pause option label on [`MILESTONE_HUMAN_CHECK_ACTION_KIND`] decision cards.
pub const MILESTONE_HUMAN_CHECK_PAUSE_OPTION: &str = "Pause auto-drive";

/// Returns the canonical `work_queue_handouts.shift_id` for an `auto_drive` milestone.
#[must_use]
pub fn milestone_auto_drive_shift_id(milestone_id: &str) -> String {
    format!("{MILESTONE_AUTO_DRIVE_SHIFT_PREFIX}{}", milestone_id.trim())
}

/// Whether prior handouts in `shift_id` block handing `item_id` out again right now.
///
/// - Any `open` handout blocks immediately.
/// - More than [`MAX_WORK_QUEUE_RETURNS`] `returned` handouts block immediately.
/// - In normal human project shifts, any `finished` handout blocks re-handout for the rest of the
///   shift.
/// - In long-lived `milestone:` auto-drive shifts, a task with fewer than
///   [`MAX_AUTO_DRIVE_FINISHED_ATTEMPTS`] `finished` handouts may be handed out again once its
///   `updated_at` timestamp moves strictly past the newest `finished` handout's `closed_at` (for
///   example after an operator moves it back to `ready` or the queue reclaims an unassigned
///   `in_progress` task).
#[must_use]
pub fn is_work_queue_item_blocked(
    shift_id: &str,
    item_id: &str,
    item_updated_at: &str,
    handouts: &[WorkQueueHandout],
) -> bool {
    let mut returned: i64 = 0;
    let mut finished: i64 = 0;
    let mut latest_finished_closed_at: Option<&str> = None;

    for handout in handouts {
        if handout.shift_id != shift_id || handout.item_id != item_id {
            continue;
        }
        match handout.state {
            HandoutState::Open => return true,
            HandoutState::Returned => returned += 1,
            HandoutState::Finished => {
                finished += 1;
                if let Some(closed_at) = handout.closed_at.as_deref()
                    && latest_finished_closed_at.is_none_or(|prev| closed_at > prev)
                {
                    latest_finished_closed_at = Some(closed_at);
                }
            }
        }
    }

    if returned > MAX_WORK_QUEUE_RETURNS {
        return true;
    }
    if finished == 0 {
        return false;
    }
    if !shift_id.starts_with(MILESTONE_AUTO_DRIVE_SHIFT_PREFIX) {
        return true;
    }
    if finished >= MAX_AUTO_DRIVE_FINISHED_ATTEMPTS {
        return true;
    }
    latest_finished_closed_at.is_none_or(|closed_at| item_updated_at <= closed_at)
}

/// The time during which the hub hands out tasks for one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkQueueShift {
    /// Project this shift hands out tasks for.
    pub project_slug: String,
    /// Stays the same when the stop time moves, so a task is still offered once per shift.
    pub id: String,
    /// No task is handed out from this time on.
    pub stop_at: String,
    pub started_at: String,
    pub started_by: String,
}

impl WorkQueueShift {
    /// Whether tasks may still be handed out at `now`, an RFC 3339 UTC timestamp as the hub writes
    /// them.
    #[must_use]
    pub fn is_active(&self, now: &str) -> bool {
        self.stop_at.as_str() > now
    }
}

/// Where one task handed to one agent stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoutState {
    /// The turn has not finished.
    Open,
    /// The agent had its turn. The task is not offered again this shift.
    Finished,
    /// The agent never got to the task, so it may be offered to another.
    Returned,
}

impl HandoutState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Finished => "finished",
            Self::Returned => "returned",
        }
    }
}

impl std::str::FromStr for HandoutState {
    type Err = crate::BridgeError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "open" => Ok(Self::Open),
            "finished" => Ok(Self::Finished),
            "returned" => Ok(Self::Returned),
            other => Err(crate::BridgeError::InvalidInput(format!(
                "unknown handout state '{other}'"
            ))),
        }
    }
}

/// One task handed to one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkQueueHandout {
    pub id: String,
    pub shift_id: String,
    pub item_id: String,
    pub agent_id: String,
    pub project_slug: String,
    /// The message that starts the agent's turn.
    pub message_seq: i64,
    pub state: HandoutState,
    /// Why it ended, when there is something to say.
    pub note: Option<String>,
    pub created_at: String,
    pub closed_at: Option<String>,
}

/// A request to hand one ready task to one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandOutTask {
    pub shift_id: String,
    pub item_id: String,
    pub agent_id: String,
    /// How long the agent holds the claim unless it renews it.
    pub lease_secs: u64,
    /// When `true`, allows handing out a task without an active project shift, provided the task
    /// belongs to an `Active` milestone with `auto_drive = true` in the same project.
    #[serde(default)]
    pub allow_milestone_auto_drive: bool,
}

/// A request to end an open handout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseHandout {
    pub id: String,
    pub state: HandoutState,
    pub note: Option<String>,
    /// Puts the task back to ready, if the agent still holds it and has not moved it on.
    pub release: bool,
}

/// Explicit per-project opt-in controlling whether an agent may be handed tasks from that
/// project's work queue.
///
/// Only the agent's human counterpart (the hub owner for owner agents, or the owning member's
/// human sign-in for member agents) may change this setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkQueueAgentOptIn {
    pub project_slug: String,
    pub agent_id: String,
    pub opted_in: bool,
    pub opted_in_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opted_in_member_id: Option<String>,
    pub updated_at: String,
}
