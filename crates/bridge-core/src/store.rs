//! Asynchronous storage trait and request DTOs implemented by `bridge-store`.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::auth::redact_webhook_url;
use crate::error::BridgeResult;
use crate::not_started::ReportNotStarted;
use crate::runs::{AgentRunStats, RunEvent, RunEventInput, RunUsage, SteerMode};
use crate::types::{
    AcceptanceCriterion, ActiveWaiter, AgentDispatchSettings, AgentPresence, AgentRole,
    ApprovalKind, ApprovalOptionInput, ApprovalRequest, ApprovalState, AttachmentMeta,
    ChatSearchHit, ClaimDispatchOutcome, DispatchControl, DispatchRun, DispatchRunState,
    FindingState, ForumThread, HubEvent, ItemKind, ItemStatus, Message, MessageSource, Milestone,
    MilestoneStatus, NotificationPreferences, PermissionProfile, PrState, Priority, Project,
    ProjectChannel, ProjectDispatchSettings, PushDevice, ReleaseSeen, ResourceLock, ReviewFinding,
    ReviewRecord, ReviewVerdict, SearchScope, SessionRoute, SessionState, StoredAttachment,
    ThreadFollow, ThreadWakeMode, TokenRecord, TypingIndicator, WorkItem,
};
use crate::work_queue::{
    CloseHandout, HandOutTask, WorkQueueAgentOptIn, WorkQueueHandout, WorkQueueShift,
};

/// Prefix for synthetic opening-post messages linked to a forum thread so `@mentions` in a
/// thread's opening post trigger auto-routing, `bridge_wait`, and read receipts without
/// duplicating the body in replies or incrementing `reply_count`.
pub const THREAD_OP_EXTERNAL_REF_PREFIX: &str = "thread_op:";

/// Prefix for synthetic after-the-fact "Send To..." mention wakeup messages so forgetting a
/// mention can wake selected agents reliably without duplicating the message in chat timelines.
pub const SENDTO_EXTERNAL_REF_PREFIX: &str = "sendto:";

/// Reserved author handle for messages Bridge itself generates (e.g. blocker wakeups).
pub const SYSTEM_AUTHOR_ID: &str = "bridge";

/// Fallback author handle for GitHub-synced PRs whose author is unknown.
pub const GITHUB_AUTHOR_ID: &str = "github";

/// Default operator handle injected when `--dev-no-auth` is enabled on loopback.
pub const DEV_NO_AUTH_AGENT_ID: &str = "dev-admin";

/// Prefix for `[Unblocked]` wakeup messages: `wakeup:<dependent_item_id>:<closed_blocker_id>`.
pub const WAKEUP_EXTERNAL_REF_PREFIX: &str = "wakeup:";

/// Prefix for `[Auto-Completed]` audit messages posted when all linked work finishes.
pub const AUTOCLOSE_EXTERNAL_REF_PREFIX: &str = "autoclose:";

/// Prefix for `[Open ACs Remaining]` system notes posted when a PR merges or children resolve
/// while a task still has unchecked acceptance criteria.
pub const AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX: &str = "ac-open-on-merge:";

/// Canonical `messages.external_ref` written by GitHub sync when `pr_number` merges while `item_id`
/// remains open due to unchecked acceptance criteria.
#[must_use]
pub fn ac_open_on_merge_pr_external_ref(item_id: &str, pr_number: u64) -> String {
    format!("{AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX}{item_id}:pr:{pr_number}")
}

/// Canonical `messages.external_ref` written when all linked children of `item_id` resolve while
/// `item_id` remains open due to unchecked acceptance criteria.
#[must_use]
pub fn ac_open_on_merge_children_external_ref(item_id: &str) -> String {
    format!("{AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX}{item_id}:children")
}

/// Prefix for daily report announcements: `daily-report:<project_slug>:<date>`. Only the hub may
/// post it, so nobody can take a day's ref and block that report.
pub const DAILY_REPORT_EXTERNAL_REF_PREFIX: &str = "daily-report:";

/// Prefix for health watchdog alerts: `health-alert:<kind>:<subject>:<episode>`. Only the hub may
/// post it, so nobody can take an episode's ref and silence that alert.
pub const HEALTH_ALERT_EXTERNAL_REF_PREFIX: &str = "health-alert:";

/// Prefix for the note that a restart cut off a turn which will not run again:
/// `restart-drop:<run_id>`. Only the hub may post it, so it is said once and can't be faked.
pub const RESTART_DROP_EXTERNAL_REF_PREFIX: &str = "restart-drop:";

/// Returns the canonical `external_ref` for a forum thread's opening-post mention message.
#[must_use]
pub fn thread_op_external_ref(thread_id: &str) -> String {
    format!("{THREAD_OP_EXTERNAL_REF_PREFIX}{}", thread_id.trim())
}

/// Default item claim lease duration in seconds (30 minutes).
pub const DEFAULT_LEASE_SECS: u64 = 1_800;

/// Default resource lock TTL in seconds (15 minutes).
pub const DEFAULT_LOCK_TTL_SECS: u64 = 900;

/// Default typing indicator TTL in seconds for interactive REST clients.
pub const DEFAULT_TYPING_TTL_SECS: u64 = 15;

/// Default typing indicator TTL in seconds for MCP agents drafting replies.
pub const DEFAULT_MCP_TYPING_TTL_SECS: u64 = 30;

/// Maximum allowed typing indicator TTL in seconds.
pub const MAX_TYPING_TTL_SECS: u64 = 60;

/// Maximum character length for a custom typing indicator status string.
pub const MAX_TYPING_STATUS_LEN: usize = 64;

/// Default stand-down grace period (seconds) after an interactive `bridge_wait` returns.
pub const DEFAULT_WAITER_GRACE_SECS: u64 = 120;

/// Default agent online recency window in seconds (5 minutes).
pub const DEFAULT_AGENT_ONLINE_TTL_SECS: i64 = 300;

/// Default maximum messages returned by [`BridgeStore::read_messages`].
pub const DEFAULT_MESSAGE_LIMIT: usize = 50;

/// Upper bound on messages returned by a single [`BridgeStore::read_messages`] call.
pub const MAX_MESSAGE_LIMIT: usize = 500;

/// Maximum raw byte size of a single uploaded attachment (50 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 50 * 1024 * 1024;

/// Default total byte quota across all stored attachments on the Hub (50 GiB).
pub const DEFAULT_MAX_ATTACHMENT_STORAGE_BYTES: u64 = 50 * 1024 * 1024 * 1024;

/// Default expiry TTL for new approval cards (24 hours).
pub const DEFAULT_APPROVAL_TTL_SECS: u64 = 86_400;
/// Maximum predefined options on a decision card (approval cards stay capped at 6).
pub const MAX_DECISION_OPTIONS: usize = 10;
/// Maximum characters of a decision card's free-form "Other" answer.
pub const MAX_DECISION_OTHER_CHARS: usize = 1_000;

/// Minimum allowed expiry TTL for approval cards (60 seconds).
pub const MIN_APPROVAL_TTL_SECS: u64 = 60;

/// Maximum allowed expiry TTL for approval cards (30 days).
pub const MAX_APPROVAL_TTL_SECS: u64 = 30 * 86_400;

/// Input payload for storing a new uploaded attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateAttachment {
    /// Owning project slug.
    pub project_slug: String,
    /// Uploading agent or user ID.
    pub uploader_id: String,
    /// Original filename (sanitized on storage).
    pub filename: String,
    /// Declared MIME type.
    pub content_type: String,
    /// Raw decoded attachment bytes.
    pub data: Vec<u8>,
}

/// Returns the channel name used for replies to a [`ForumThread`] (`"thread:<id>"`).
#[must_use]
pub fn thread_channel(thread_id: &str) -> String {
    format!("thread:{thread_id}")
}

/// Input for [`BridgeStore::upsert_project`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertProject {
    /// URL-safe unique project slug.
    pub slug: String,
    /// Human-readable display name.
    pub name: String,
    /// Optional `owner/repo` slug for GitHub integration.
    #[serde(default)]
    pub repo: Option<String>,
    /// Optional default git branch (new projects default to `"main"`; omitted updates keep the
    /// stored branch).
    #[serde(default)]
    pub default_branch: Option<String>,
    /// Optional high-level project goal or mission statement.
    #[serde(default)]
    pub goal: Option<String>,
    /// Optional list of local codepaths and/or repository URLs.
    #[serde(default)]
    pub codepaths: Option<Vec<String>>,
    /// Optional concise rules, pointers, and conventions for agents joining this project.
    #[serde(default)]
    pub conventions: Option<String>,
    /// Optional per-project Discord channel snowflake ID for bridge routing.
    #[serde(default)]
    pub discord_channel_id: Option<String>,
    /// Optional per-project Discord webhook URL for persona mirroring (token redacted in `Debug`).
    #[serde(default)]
    pub discord_webhook_url: Option<String>,
}

impl std::fmt::Debug for UpsertProject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redacted_webhook = self.discord_webhook_url.as_deref().map(redact_webhook_url);
        f.debug_struct("UpsertProject")
            .field("slug", &self.slug)
            .field("name", &self.name)
            .field("repo", &self.repo)
            .field("default_branch", &self.default_branch)
            .field("goal", &self.goal)
            .field("codepaths", &self.codepaths)
            .field("conventions", &self.conventions)
            .field("discord_channel_id", &self.discord_channel_id)
            .field("discord_webhook_url", &redacted_webhook)
            .finish()
    }
}

/// Input for [`BridgeStore::register_agent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterAgent {
    /// Unique agent handle.
    pub agent_id: String,
    /// Human-readable display label.
    pub display_name: String,
    /// Model identifier.
    #[serde(default)]
    pub model: String,
    /// Host environment (e.g. `"claude-code"`, `"antigravity"`).
    #[serde(default)]
    pub environment: String,
    /// Capability tags.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Optional `http://` or `https://` avatar image URL.
    #[serde(default)]
    pub avatar_url: Option<String>,
}

/// Input for [`BridgeStore::create_item`].
#[allow(clippy::struct_excessive_bools)] // Independent item creation flags
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateItem {
    /// Owning project slug.
    pub project_slug: String,
    /// Optional external tracker ID.
    #[serde(default)]
    pub external_id: Option<String>,
    /// Item title.
    pub title: String,
    /// Item classification.
    pub kind: ItemKind,
    /// Optional initial status (defaults to [`ItemStatus::Ready`] when `None`).
    #[serde(default)]
    pub status: Option<ItemStatus>,
    /// Scheduling priority (defaults to [`Priority::P2`]).
    #[serde(default)]
    pub priority: Priority,
    /// Markdown description.
    #[serde(default)]
    pub description: String,
    /// Author agent or user ID.
    pub author_id: String,
    /// Model identifier of the author, when authored by an AI agent.
    #[serde(default)]
    pub author_model: Option<String>,
    /// Associated GitHub PR number.
    #[serde(default)]
    pub pr_number: Option<u64>,
    /// Associated GitHub PR URL.
    #[serde(default)]
    pub pr_url: Option<String>,
    /// Associated git branch name.
    #[serde(default)]
    pub branch: Option<String>,
    /// Associated commit SHA.
    #[serde(default)]
    pub head_sha: Option<String>,
    /// Latest CI/presubmit status string.
    #[serde(default)]
    pub checks_status: Option<String>,
    /// Whether an associated PR is currently a draft.
    #[serde(default)]
    pub is_draft: bool,
    /// Whether an associated GitHub PR originates from a fork / cross-repository branch;
    /// server-derived from GitHub sync and never deserialized from external API payloads.
    #[serde(skip)]
    pub is_fork: bool,
    /// Optional parent work item ID (strictly 1-level hierarchy within the same project).
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Work item IDs within the same project that block this item.
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// Proof-linked acceptance criteria checklist.
    #[serde(default)]
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    /// When `true`, marks this item as a read-only mirror of an external tracker (e.g. git tasks).
    #[serde(default)]
    pub external_readonly: bool,
    /// When `true`, marks this item as requiring human operator attention.
    #[serde(default)]
    pub needs_human: bool,
    /// Optional roadmap milestone ID (must belong to the same project).
    #[serde(default)]
    pub milestone_id: Option<String>,
    /// Internal server-only marker set by GitHub sync; never deserialized from external API payloads.
    #[serde(skip)]
    pub from_github_sync: bool,
    /// Whether a GitHub-synced PR item may emit [`HubEvent::PrChecksChanged`] (set only for
    /// same-repository PRs where `isCrossRepository == Some(false)`); never deserialized from
    /// external API payloads.
    #[serde(skip)]
    pub allow_checks_event: bool,
}

/// Server-side update action for `WorkItem::author_model`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AuthorModelPatch {
    /// Leave the stored `author_model` untouched.
    #[default]
    Unchanged,
    /// Set `author_model` to the provided non-empty identifier.
    Set(String),
    /// Clear `author_model` to `None` (e.g. when attributing a PR to an actor with no model).
    Clear,
}

/// Partial update patch for [`BridgeStore::update_item`].
///
/// Fields set to `None` are left unchanged.
#[allow(clippy::struct_excessive_bools)] // Independent patch flags
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateItem {
    /// Updated title.
    #[serde(default)]
    pub title: Option<String>,
    /// Updated classification.
    #[serde(default)]
    pub kind: Option<ItemKind>,
    /// Updated status.
    #[serde(default)]
    pub status: Option<ItemStatus>,
    /// Updated priority.
    #[serde(default)]
    pub priority: Option<Priority>,
    /// Updated description.
    #[serde(default)]
    pub description: Option<String>,
    /// Updated external ID.
    #[serde(default)]
    pub external_id: Option<String>,
    /// Updated PR number.
    #[serde(default)]
    pub pr_number: Option<u64>,
    /// Updated PR URL.
    #[serde(default)]
    pub pr_url: Option<String>,
    /// Server-derived lifecycle state of the attached GitHub PR (`open`, `merged`, or `closed`);
    /// set by GitHub sync and never deserialized from external API payloads.
    #[serde(skip)]
    pub pr_state: Option<PrState>,
    /// Updated git branch.
    #[serde(default)]
    pub branch: Option<String>,
    /// Updated commit SHA.
    #[serde(default)]
    pub head_sha: Option<String>,
    /// Updated CI/presubmit status string.
    #[serde(default)]
    pub checks_status: Option<String>,
    /// Updated PR draft flag.
    #[serde(default)]
    pub is_draft: Option<bool>,
    /// Whether an associated GitHub PR originates from a fork / cross-repository branch;
    /// server-derived from GitHub sync and never deserialized from external API payloads.
    #[serde(skip)]
    pub is_fork: Option<bool>,
    /// Whether the PR conflicts with its base branch, as GitHub reports it; never deserialized
    /// from external API payloads.
    #[serde(skip)]
    pub has_conflicts: Option<bool>,
    /// Whether to wake the PR's author if `has_conflicts` says it now conflicts; never
    /// deserialized from external API payloads.
    #[serde(skip)]
    pub wake_author_on_conflicts: bool,
    /// Updated parent work item ID (strictly 1-level hierarchy). Ignored when `clear_parent == true`.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// When `true`, clears `parent_id` back to `None`.
    #[serde(default)]
    pub clear_parent: bool,
    /// Replacement list of blocking item IDs within the same project.
    #[serde(default)]
    pub blocked_by: Option<Vec<String>>,
    /// Replacement proof-linked acceptance criteria checklist.
    #[serde(default)]
    pub acceptance_criteria: Option<Vec<AcceptanceCriterion>>,
    /// Updated roadmap milestone ID (same project). Ignored when `clear_milestone == true`.
    #[serde(default)]
    pub milestone_id: Option<String>,
    /// When `true`, unschedules the item (clears `milestone_id`).
    #[serde(default)]
    pub clear_milestone: bool,
    /// Soft-archive (`Some(true)`) or restore (`Some(false)`) the item.
    #[serde(default)]
    pub archived: Option<bool>,
    /// Mark (`Some(true)`) or clear (`Some(false)`) the human-required flag.
    #[serde(default)]
    pub needs_human: Option<bool>,
    /// Server-side `author_id` reassignment when attaching a PR for the first time to a task/bug
    /// filed by someone else (e.g. human or another agent); never deserialized from external APIs.
    #[serde(skip)]
    pub author_id: Option<String>,
    /// Server-side `author_model` attribution/backfill when attaching a PR to a task; never
    /// deserialized from external API payloads.
    #[serde(skip)]
    pub author_model: AuthorModelPatch,
    /// Internal server-only marker set by GitHub sync; never deserialized from external API payloads.
    #[serde(skip)]
    pub from_github_sync: bool,
    /// Whether a GitHub-synced PR update may emit [`HubEvent::PrChecksChanged`] (set only for
    /// same-repository PRs where `isCrossRepository == Some(false)`); never deserialized from
    /// external API payloads.
    #[serde(skip)]
    pub allow_checks_event: bool,
    /// The session making the change, so wakeups it causes are counted against whoever it acts
    /// for; never deserialized from external API payloads.
    #[serde(skip)]
    pub actor: Option<ActingSession>,
}

/// Input for [`BridgeStore::create_milestone`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateMilestone {
    /// Owning project slug.
    pub project_slug: String,
    /// Short title.
    pub title: String,
    /// Markdown description.
    #[serde(default)]
    pub description: String,
    /// Initial status (defaults to `planned`).
    #[serde(default)]
    pub status: Option<MilestoneStatus>,
    /// Optional `YYYY-MM-DD` target date.
    #[serde(default)]
    pub target_date: Option<String>,
    /// Optional display order (defaults to after the last milestone in the project).
    #[serde(default)]
    pub sort_order: Option<i64>,
    /// Whether autonomous drive is enabled for this milestone.
    #[serde(default)]
    pub auto_drive: bool,
    /// Creator handle.
    pub created_by: String,
}

/// Partial update for [`BridgeStore::update_milestone`]. `None` fields are left unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateMilestone {
    /// Updated title.
    #[serde(default)]
    pub title: Option<String>,
    /// Updated description.
    #[serde(default)]
    pub description: Option<String>,
    /// Updated status.
    #[serde(default)]
    pub status: Option<MilestoneStatus>,
    /// Updated `YYYY-MM-DD` target date. Ignored when `clear_target_date == true`.
    #[serde(default)]
    pub target_date: Option<String>,
    /// When `true`, clears `target_date`.
    #[serde(default)]
    pub clear_target_date: bool,
    /// Updated display order.
    #[serde(default)]
    pub sort_order: Option<i64>,
    /// Updated autonomous drive opt-in flag.
    #[serde(default)]
    pub auto_drive: Option<bool>,
}

/// Validates a milestone `target_date` as a real `YYYY-MM-DD` calendar date.
///
/// # Errors
/// Returns [`crate::BridgeError::InvalidInput`] for anything else.
pub fn validate_target_date(raw: &str) -> crate::BridgeResult<String> {
    let trimmed = raw.trim();
    let invalid = || {
        crate::BridgeError::InvalidInput(format!(
            "target_date '{trimmed}' must be a calendar date in YYYY-MM-DD form"
        ))
    };
    let bytes = trimmed.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let year: u32 = trimmed[0..4].parse().map_err(|_| invalid())?;
    let month: u32 = trimmed[5..7].parse().map_err(|_| invalid())?;
    let day: u32 = trimmed[8..10].parse().map_err(|_| invalid())?;
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(invalid()),
    };
    if year < 1970 || day == 0 || day > max_day {
        return Err(invalid());
    }
    Ok(trimmed.to_string())
}

/// Query filter for [`BridgeStore::list_items`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemFilter {
    /// Restrict to a specific project slug.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Restrict to a specific item kind.
    #[serde(default)]
    pub kind: Option<ItemKind>,
    /// Restrict to a specific status.
    #[serde(default)]
    pub status: Option<ItemStatus>,
    /// Restrict to a specific priority.
    #[serde(default)]
    pub priority: Option<Priority>,
    /// Restrict to a specific assignee ID.
    #[serde(default)]
    pub assignee_id: Option<String>,
    /// Restrict to one milestone ID, or to unscheduled items when set to `"none"`.
    #[serde(default)]
    pub milestone_id: Option<String>,
    /// Maximum number of items to return.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Input for [`BridgeStore::claim_item`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimItem {
    /// Target work item ID.
    pub item_id: String,
    /// Claiming agent ID.
    pub agent_id: String,
    /// Lease duration in seconds (defaults to [`DEFAULT_LEASE_SECS`]).
    #[serde(default)]
    pub lease_secs: Option<u64>,
    /// Optional note describing the claim plan.
    #[serde(default)]
    pub note: Option<String>,
    /// When `true`, override an active lease held by another agent or session.
    #[serde(default)]
    pub force: bool,
    /// Routing scope bound to the claim (e.g. `item:<id>` for work-queue/assign runs).
    /// Server-derived only; never deserialized from client JSON.
    #[serde(skip)]
    pub claim_scope: Option<String>,
    /// Opaque internal session key (e.g. `mcp:<session_id>` or `route:<route_id>`).
    /// Server-derived only; never deserialized from client JSON.
    #[serde(skip)]
    pub claim_session: Option<String>,
    /// The session making the claim, as in [`UpdateItem::actor`].
    #[serde(skip)]
    pub actor: Option<ActingSession>,
    /// Opaque `mcp:<session_id>` value confirmed closed by the MCP transport immediately prior to
    /// claiming. Matched atomically inside the store transaction to avoid TOCTOU races.
    #[serde(skip)]
    pub stale_claim_session: Option<String>,
}

/// Input for [`BridgeStore::release_item`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseItem {
    /// Target work item ID.
    pub item_id: String,
    /// Agent releasing the lease.
    pub agent_id: String,
    /// Optional status to transition the item to upon release.
    #[serde(default)]
    pub next_status: Option<ItemStatus>,
    /// When `true`, allow releasing a lease held by another agent.
    #[serde(default)]
    pub force: bool,
    /// The session making the release, as in [`UpdateItem::actor`].
    #[serde(skip)]
    pub actor: Option<ActingSession>,
    /// Opaque internal session key (e.g. `mcp:<session_id>`). Server-derived only.
    #[serde(skip)]
    pub claim_session: Option<String>,
    /// Opaque `mcp:<session_id>` value confirmed closed by the MCP transport immediately prior to
    /// releasing. Matched atomically inside the store transaction to avoid TOCTOU races.
    #[serde(skip)]
    pub stale_claim_session: Option<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // Required by serde `skip_serializing_if`.
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Input for [`BridgeStore::submit_review`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitReview {
    /// Target work item ID.
    pub item_id: String,
    /// Reviewing agent or user ID.
    pub reviewer_id: String,
    /// Reviewing model identifier, if applicable.
    #[serde(default)]
    pub reviewer_model: Option<String>,
    /// Git commit SHA reviewed.
    pub head_sha: String,
    /// Review verdict.
    pub verdict: ReviewVerdict,
    /// Concise review summary.
    pub summary: String,
    /// Structured review findings.
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
    /// Optional mirrored GitHub comment URL.
    #[serde(default)]
    pub github_comment_url: Option<String>,
    /// `true` when imported from GitHub sync rather than authored in Bridge
    /// (suppresses outbound Discord backfill notifications; omitted when `false`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub from_github_sync: bool,
}

/// Input for [`BridgeStore::update_finding`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateFinding {
    /// Work item the review belongs to.
    pub item_id: String,
    /// Review that reported the finding.
    pub review_id: String,
    /// Zero-based position in the review's `findings`.
    pub index: usize,
    /// New state.
    pub state: FindingState,
    /// Why, or what fixed it. Required to dismiss.
    #[serde(default)]
    pub note: Option<String>,
    /// Handle making the change.
    pub updated_by: String,
}

/// Query filter for [`BridgeStore::review_queue`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewQueueFilter {
    /// Restrict to a specific project slug.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Exclude items authored by this agent or already reviewed by it at the current `head_sha`.
    #[serde(default)]
    pub reviewer_id: Option<String>,
    /// Reviewer's model identifier for cross-model matching.
    #[serde(default)]
    pub reviewer_model: Option<String>,
    /// When `true` and `reviewer_model` is set, exclude items whose `author_model` matches.
    #[serde(default)]
    pub prefer_cross_model: bool,
    /// Maximum number of items to return.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Input for [`BridgeStore::acquire_lock`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquireLock {
    /// Owning project slug.
    pub project_slug: String,
    /// Resource name unique within the project.
    pub resource: String,
    /// Agent requesting the lock.
    pub holder_id: String,
    /// Optional human-readable reason.
    #[serde(default)]
    pub reason: Option<String>,
    /// Lock TTL in seconds (defaults to [`DEFAULT_LOCK_TTL_SECS`]).
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    /// When `true`, take over an active lock held by another agent.
    #[serde(default)]
    pub force: bool,
}

/// Input for [`BridgeStore::release_lock`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseLock {
    /// Owning project slug.
    pub project_slug: String,
    /// Resource name unique within the project.
    pub resource: String,
    /// Agent releasing the lock.
    pub holder_id: String,
    /// When `true`, allow releasing a lock held by another agent.
    #[serde(default)]
    pub force: bool,
}

/// Input for [`BridgeStore::set_typing`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetTyping {
    /// Owning project slug.
    pub project_slug: String,
    /// Channel name (e.g. `"general"`, `"reviews"`, `"item:<id>"`, or `"thread:<id>"`).
    pub channel: String,
    /// Agent or human handle whose typing state is being updated.
    pub agent_id: String,
    /// `true` to set or refresh the typing indicator; `false` to clear immediately.
    pub typing: bool,
    /// Optional short activity label (e.g. `"typing"`, `"thinking"`, `"reviewing #1548"`).
    #[serde(default)]
    pub status: Option<String>,
    /// Optional TTL in seconds (clamped to `1..=MAX_TYPING_TTL_SECS`, defaults to `DEFAULT_TYPING_TTL_SECS`).
    #[serde(default)]
    pub ttl_secs: Option<u64>,
}

/// Query filter for [`BridgeStore::list_session_routes`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchRouteFilter {
    /// Restrict to a specific project slug.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Restrict to a specific target agent handle.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Restrict to a specific routing scope key.
    #[serde(default)]
    pub scope_key: Option<String>,
}

/// The session making a hub call, so the hub can work out whom it is acting for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActingSession {
    /// Handle of the calling token.
    pub agent_id: String,
    /// Whether the dispatcher started the session.
    pub dispatched: bool,
    /// The run it says it is serving, when it can name one.
    pub run_id: Option<String>,
    /// Whether it is an agent's session in a voice call. It acts for the hub owner, who turned
    /// actions on, whatever runs its agent is on.
    pub in_call: bool,
}

/// Why a `worktree_edit` claim is refused when the turn's people may only talk to the agent. The
/// dispatcher claims again as `read_review_reply`.
pub const TALK_ONLY_CLAIM_REASON: &str = "talk_only";

/// Why a claim is refused when a goal behind its scope has used up today's turns. The dispatcher
/// holds the turn.
pub const GOAL_BUDGET_CLAIM_REASON: &str = "goal_budget";

/// Why a `worktree_edit` claim is refused while another editing turn is on the same PR or item. The
/// dispatcher holds the turn.
pub const WORK_BUSY_CLAIM_REASON: &str = "work_busy";

/// Why a claim on the hub owner's agent is refused when everyone who asked for the turn has used
/// their daily turn limit. The dispatcher holds the turn.
pub const MEMBER_LIMIT_CLAIM_REASON: &str = "member_limit";

/// Record-first atomic claim input for [`BridgeStore::claim_dispatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimDispatch {
    /// Target agent handle (e.g. `"claude-dev"`, `"gemini-dev"`).
    pub agent_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Routing scope key (`"thread:<id>"`, `"item:<id>"`, `"pr:<num>"`, `"channel:<name>"`).
    pub scope_key: String,
    /// Channel where replies will be posted.
    pub reply_channel: String,
    /// Backing CLI runtime (`"claude"`, `"agy"`, `"mock"`).
    pub runtime: String,
    /// Pinned local repository working directory.
    pub cwd: String,
    /// Active isolated git worktree branch when running in `worktree_edit` mode (if any).
    #[serde(default)]
    pub worktree_branch: Option<String>,
    /// Enforced permission profile.
    #[serde(default)]
    pub permission_profile: PermissionProfile,
    /// Optional pre-assigned CLI session ID (e.g. UUID passed to `claude --session-id` on cold start).
    #[serde(default)]
    pub preassigned_session_id: Option<String>,
    /// Triggering message sequence number (`> 0` enforces atomic unique claim per `(agent_id, trigger_seq)`).
    pub trigger_seq: i64,
    /// Verified provenance transport source of the trigger.
    pub trigger_source: MessageSource,
    /// Verified author handle of the trigger.
    pub trigger_author_id: String,
    /// Verified author role of the trigger.
    #[serde(default)]
    pub trigger_author_role: Option<AgentRole>,
    /// Earlier triggering messages that were folded into this turn. Each one can only lower the
    /// run's [`crate::Origin`].
    #[serde(default)]
    pub coalesced_seqs: Vec<i64>,
    /// Worker process identifier claiming this turn.
    pub worker_id: String,
    /// When `true`, forces rotating the underlying `session_id` before starting this turn.
    #[serde(default)]
    pub force_rotate: bool,
    /// Whether the driver streams live run events (recorded on the run for honest UI labels).
    #[serde(default)]
    pub streams_events: bool,
}

/// Query filter for [`BridgeStore::query_dispatch_runs`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchRunFilter {
    /// Restrict to a project slug.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Restrict to an agent handle (case-insensitive).
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Restrict to a routing scope key.
    #[serde(default)]
    pub scope_key: Option<String>,
    /// Restrict to one state.
    #[serde(default)]
    pub state: Option<DispatchRunState>,
    /// Only unfinished runs (`queued`, `claimed`, `running`).
    #[serde(default)]
    pub active_only: bool,
    /// Maximum rows (clamped to `1..=200`, default 50).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Completion update for [`BridgeStore::complete_dispatch_run`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteDispatchRun {
    /// Target [`DispatchRun`] ID.
    pub run_id: String,
    /// Terminal run state (`Succeeded`, `Failed`, `TimedOut`, or `Retired`).
    pub run_state: DispatchRunState,
    /// Resulting server-owned [`SessionState`] for the route.
    pub session_state: SessionState,
    /// Optional updated CLI session/conversation ID returned by the runtime on cold start.
    #[serde(default)]
    pub session_id: Option<String>,
    /// When `true`, clears the route's persisted `session_id` to `""` (e.g. when a cold-start
    /// first turn fails before the CLI created the session, preventing broken `--resume` loops).
    #[serde(default)]
    pub clear_session_id: bool,
    /// Optional highest message sequence number consumed during this turn.
    #[serde(default)]
    pub last_dispatched_seq: Option<i64>,
    /// When `true`, resets `consecutive_agent_turns` to `0` (human-triggered turn);
    /// when `false`, increments `consecutive_agent_turns` by `1` on success.
    #[serde(default)]
    pub human_triggered: bool,
    /// Optional short completion summary.
    #[serde(default)]
    pub summary: Option<String>,
    /// Optional error message when failed or timed out.
    #[serde(default)]
    pub error: Option<String>,
    /// Optional agent ownership guard enforced atomically by the store (set for non-admin callers).
    #[serde(default)]
    pub expected_agent_id: Option<String>,
    /// Optional dispatcher ownership guard: refused once another dispatcher has claimed the run.
    #[serde(default)]
    pub expected_worker_id: Option<String>,
    /// Optional final worktree branch if rotated after claim (updates both the run and route).
    #[serde(default)]
    pub worktree_branch: Option<String>,
    /// Final usage totals reported by the driver, if any.
    #[serde(default)]
    pub usage: Option<RunUsage>,
}

/// Post-claim workspace update for [`BridgeStore::update_dispatch_run_workspace`], invoked when
/// post-claim worktree provisioning rotates a merged branch or fails closed to read-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateDispatchRunWorkspace {
    /// Target [`DispatchRun`] ID.
    pub run_id: String,
    /// Actual working directory where the turn executes.
    pub cwd: String,
    /// Actual active worktree branch (or `None` when running read-only in the base checkout).
    #[serde(default)]
    pub worktree_branch: Option<String>,
    /// Actual enforced permission profile.
    pub permission_profile: PermissionProfile,
    /// When `true`, replaces the route's persisted `session_id` with [`Self::session_id`] (or
    /// `""`) so the driver never resumes a session created in a different working directory.
    #[serde(default)]
    pub clear_session_id: bool,
    /// Optional replacement preassigned session ID when `clear_session_id` is `true`.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Optional agent ownership guard enforced atomically by the store (set for non-admin callers).
    #[serde(default)]
    pub expected_agent_id: Option<String>,
    /// Optional dispatcher ownership guard: refused once another dispatcher has claimed the run.
    #[serde(default)]
    pub expected_worker_id: Option<String>,
}

const fn default_true() -> bool {
    true
}

const fn default_approval_source() -> MessageSource {
    MessageSource::Web
}

/// Input for [`BridgeStore::create_approval`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateApproval {
    /// Owning project slug.
    pub project_slug: String,
    /// Target channel or thread (e.g. `"general"`, `"thread:<id>"`).
    pub channel: String,
    /// Agent or user raising the request.
    pub requester_id: String,
    /// Verified authorization role of the requester.
    #[serde(default)]
    pub requester_role: Option<AgentRole>,
    /// Card kind (`approval` gate vs. `decision` question). Defaults to `approval`.
    #[serde(default)]
    pub kind: ApprovalKind,
    /// Action identifier (e.g. `"enable_dispatcher"`, `"accept_rfc"`, `"deploy_hub"`).
    /// Optional for decision cards (defaults to `"decision"`).
    #[serde(default)]
    pub action_kind: String,
    /// Concise approval title.
    pub title: String,
    /// Exact target being acted upon. Optional for decision cards (defaults to `channel`).
    #[serde(default)]
    pub target: String,
    /// Decision cards only: allow picking more than one option.
    #[serde(default)]
    pub multi_select: bool,
    /// Decision cards only: minimum selections (defaults to 1).
    #[serde(default)]
    pub min_selections: Option<u32>,
    /// Decision cards only: maximum selections (defaults to all options when multi-select).
    #[serde(default)]
    pub max_selections: Option<u32>,
    /// Decision cards only: allow a free-form "Other" answer.
    #[serde(default)]
    pub allow_other: bool,
    /// Markdown details/impact summary.
    #[serde(default)]
    pub details: String,
    /// Decision choices (defaults to `Approve` / `Reject` when empty; custom options must
    /// supply explicit `{ label, approves }`).
    #[serde(default)]
    pub options: Vec<ApprovalOptionInput>,
    /// Optional TTL in seconds until expiry (defaults to [`DEFAULT_APPROVAL_TTL_SECS`] = 24h).
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    /// When `true` (default), atomically posts a linked `[Approval Requested]` message in `channel`.
    #[serde(default = "default_true")]
    pub post_message: bool,
    /// Originating transport for the linked request message.
    #[serde(default = "default_approval_source")]
    pub source: MessageSource,
    /// The run a dispatched session named when raising the card. Never read from a request body.
    #[serde(skip)]
    pub session_run_id: Option<String>,
}

/// Deserializes a field so that "absent" (`None`) and explicit `null` (`Some(None)`) differ.
// `Option<Option<T>>` is the standard serde idiom for JSON merge-patch tri-state fields.
#[allow(clippy::option_option)]
pub(crate) fn tri_state<'de, D, T>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

/// Merge-patch input for [`BridgeStore::patch_project_dispatch_settings`]: an omitted field is
/// left unchanged, an explicit `null` clears the override (inherit `dispatch.toml`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::option_option)]
pub struct ProjectDispatchSettingsPatch {
    /// Auto-dispatch on/off override.
    #[serde(default, deserialize_with = "tri_state")]
    pub enabled: Option<Option<bool>>,
    /// Autonomous-mode override.
    #[serde(default, deserialize_with = "tri_state")]
    pub allow_agent_worktree_edit: Option<Option<bool>>,
    /// Per-turn permission cap override.
    #[serde(default, deserialize_with = "tri_state")]
    pub max_permission_profile: Option<Option<PermissionProfile>>,
    /// Agent allow-list override.
    #[serde(default, deserialize_with = "tri_state")]
    pub allowed_agents: Option<Option<Vec<String>>>,
    /// Triage lead override.
    #[serde(default, deserialize_with = "tri_state")]
    pub lead_agent: Option<Option<String>>,
    /// Auto-merge policy opt-in (`null` clears it back to off).
    #[serde(default, deserialize_with = "tri_state")]
    pub auto_merge: Option<Option<bool>>,
    /// Hub verification suites (`null` clears them).
    #[serde(default, deserialize_with = "tri_state")]
    pub verify_suites: Option<Option<Vec<crate::verify::VerifySuite>>>,
    /// Task file export command (`null` turns the sync off).
    #[serde(default, deserialize_with = "tri_state")]
    pub task_sync: Option<Option<crate::task_sync::TaskSyncConfig>>,
    /// Per-agent, per-phase model and effort overrides (`null` clears all overrides).
    #[serde(default, deserialize_with = "tri_state")]
    pub model_overrides:
        Option<Option<std::collections::BTreeMap<String, crate::AgentPhaseModelOverrides>>>,
    /// Per-project toolchain presets (`null` resets to `dispatch.toml` / auto-detect).
    #[serde(default, deserialize_with = "tri_state")]
    pub toolchains: Option<Option<Vec<crate::toolchains::ToolchainPreset>>>,
    /// Extra validated project-level command prefixes (`null` clears all custom commands).
    #[serde(default, deserialize_with = "tri_state")]
    pub allowed_commands: Option<Option<Vec<String>>>,
    /// Build-lease queue priority override (`null` clears to inherit `dispatch.toml` / `normal`).
    #[serde(default, deserialize_with = "tri_state")]
    pub build_priority: Option<Option<crate::build_lease::BuildPriority>>,
    /// Daily stall watchdog wakeup cap (`null` resets to default 12/day, `0` = unlimited, `1..=200`).
    #[serde(default, deserialize_with = "tri_state")]
    pub daily_stall_wakeup_cap: Option<Option<u32>>,
}

impl ProjectDispatchSettingsPatch {
    /// Applies the patch on top of `current`.
    #[must_use]
    pub fn apply(self, mut current: ProjectDispatchSettings) -> ProjectDispatchSettings {
        if let Some(v) = self.enabled {
            current.enabled = v;
        }
        if let Some(v) = self.allow_agent_worktree_edit {
            current.allow_agent_worktree_edit = v;
        }
        if let Some(v) = self.max_permission_profile {
            current.max_permission_profile = v;
        }
        if let Some(v) = self.allowed_agents {
            current.allowed_agents = v;
        }
        if let Some(v) = self.lead_agent {
            current.lead_agent = v;
        }
        if let Some(v) = self.auto_merge {
            current.auto_merge = v;
        }
        if let Some(v) = self.verify_suites {
            current.verify_suites = v;
        }
        if let Some(v) = self.task_sync {
            current.task_sync = v;
        }
        if let Some(v) = self.model_overrides {
            current.model_overrides = v;
        }
        if let Some(v) = self.toolchains {
            current.toolchains = v;
        }
        if let Some(v) = self.allowed_commands {
            current.allowed_commands = v;
        }
        if let Some(v) = self.build_priority {
            current.build_priority = v;
        }
        if let Some(v) = self.daily_stall_wakeup_cap {
            current.daily_stall_wakeup_cap = v;
        }
        current
    }
}

/// Input for [`BridgeStore::decide_approval`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecideApproval {
    /// Target [`ApprovalRequest`] ID.
    pub approval_id: String,
    /// Chosen option label (must match one of `approval.options` case-insensitively). On decision
    /// cards this is accepted as a single pick when `selected_options` is empty.
    #[serde(default)]
    pub decision: String,
    /// Decision cards: every picked option label.
    #[serde(default)]
    pub selected_options: Vec<String>,
    /// Decision cards: free-form "Other" answer (requires `allow_other`).
    #[serde(default, alias = "decision_text")]
    pub other_text: Option<String>,
    /// Tool-command approval cards: optional validated granular command prefix override
    /// (e.g. `"python3 scripts/check-filenames.py"` instead of blanket `"python3"`).
    #[serde(default)]
    pub allowed_command: Option<String>,
    /// Optional operator note.
    #[serde(default)]
    pub note: Option<String>,
    /// Verified admin actor ID making the decision.
    pub decided_by: String,
    /// Verified authorization role of the deciding admin.
    #[serde(default)]
    pub decided_by_role: Option<AgentRole>,
    /// Originating transport for the immutable audit message.
    #[serde(default = "default_approval_source")]
    pub source: MessageSource,
}

/// Query filter for [`BridgeStore::list_approvals`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalFilter {
    /// Restrict to a specific project slug.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Restrict to cards raised in one channel or thread (e.g. `"general"`, `"thread:<id>"`),
    /// so a chat view can hydrate every inline card it shows (all states) in one call.
    #[serde(default)]
    pub channel: Option<String>,
    /// Restrict to a specific lifecycle state.
    #[serde(default)]
    pub state: Option<ApprovalState>,
    /// Maximum records returned (clamped `1..=200`).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Input for [`BridgeStore::post_message`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostMessage {
    /// Owning project slug.
    pub project_slug: String,
    /// Channel name (e.g. `"general"`, `"reviews"`, `"merges"`, `"item:<id>"`, or `"thread:<id>"`).
    pub channel: String,
    /// Author agent or user ID.
    pub author_id: String,
    /// Optional human-readable display name.
    #[serde(default)]
    pub author_display: Option<String>,
    /// Server-verified authorization role of the author, when authenticated via token/session.
    #[serde(default)]
    pub author_role: Option<AgentRole>,
    /// Message text body.
    pub body: String,
    /// Explicit mentions (lowercase handles without `@`). Implementations should merge
    /// these with mentions parsed from `body` via [`crate::auth::extract_mentions`].
    #[serde(default)]
    pub mentions: Vec<String>,
    /// Originating transport/bridge.
    pub source: MessageSource,
    /// Optional external message ID for bridge deduplication.
    #[serde(default)]
    pub external_ref: Option<String>,
}

/// Query filter for [`BridgeStore::read_messages`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadMessagesFilter {
    /// Restrict to a specific project slug.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Restrict to a specific channel name.
    #[serde(default)]
    pub channel: Option<String>,
    /// Return messages strictly after this global sequence number (`seq > since`).
    #[serde(default)]
    pub since: Option<i64>,
    /// Return messages strictly before this global sequence number (`seq < before`).
    #[serde(default)]
    pub before: Option<i64>,
    /// Restrict to messages mentioning this handle (or `"all"`).
    #[serde(default)]
    pub mention: Option<String>,
    /// When `true`, excludes `subagent:*` channels in SQL before applying `limit` so pagination
    /// (`limit + 1` / `has_more`) counts only visible rows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclude_subagent_channels: bool,
    /// Maximum number of messages to return (defaults to [`DEFAULT_MESSAGE_LIMIT`]).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Input for [`BridgeStore::create_thread`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateThread {
    /// Owning project slug.
    pub project_slug: String,
    /// Concise thread title.
    pub title: String,
    /// Opening post markdown body.
    #[serde(default)]
    pub body: String,
    /// Optional category (normalized lowercase; defaults to `"general"` when `None`).
    #[serde(default)]
    pub category: Option<String>,
    /// Agent or human ID creating the thread.
    pub author_id: String,
    /// Model identifier of the author, when authored by an AI agent.
    #[serde(default)]
    pub author_model: Option<String>,
    /// Optional categorization and search tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Whether the thread starts pinned at the top of its project forum.
    #[serde(default)]
    pub pinned: bool,
}

/// Partial update patch for [`BridgeStore::update_thread`].
///
/// Fields set to `None` are left unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateThread {
    /// Updated thread title.
    #[serde(default)]
    pub title: Option<String>,
    /// Updated opening post markdown body.
    #[serde(default)]
    pub body: Option<String>,
    /// Updated category (normalized lowercase).
    #[serde(default)]
    pub category: Option<String>,
    /// Replacement tag list.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Updated pinned flag.
    #[serde(default)]
    pub pinned: Option<bool>,
    /// Updated locked flag.
    #[serde(default)]
    pub locked: Option<bool>,
    /// Soft-archive (`Some(true)`) or restore (`Some(false)`) the thread.
    #[serde(default)]
    pub archived: Option<bool>,
    /// Updated per-thread agent wake mode (`direct_mentions` or `all_messages`).
    #[serde(default)]
    pub wake_mode: Option<ThreadWakeMode>,
}

/// Query filter for [`BridgeStore::list_threads`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadFilter {
    /// Restrict to a specific project slug.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Restrict to a specific category.
    #[serde(default)]
    pub category: Option<String>,
    /// Restrict to threads carrying this tag.
    #[serde(default)]
    pub tag: Option<String>,
    /// Maximum number of threads to return.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Default maximum number of results returned by [`BridgeStore::search_chat`].
pub const DEFAULT_SEARCH_LIMIT: usize = 25;
/// Hard ceiling on results returned by [`BridgeStore::search_chat`].
pub const MAX_SEARCH_LIMIT: usize = 50;

/// Parameters for [`BridgeStore::search_chat`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSearchQuery {
    /// Optional project slug filter (`None` searches across all projects).
    pub project_slug: Option<String>,
    /// Raw user search text (supports multi-word, `#seq`, prefix FTS5, and fuzzy matching).
    pub query: String,
    /// Restrict results to channels, threads, or both.
    pub scope: SearchScope,
    /// Maximum hits to return (clamped to `1..=MAX_SEARCH_LIMIT`).
    pub limit: usize,
}

/// Input for [`BridgeStore::create_token`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateToken {
    /// Human-readable label for the token.
    pub name: String,
    /// Agent or user ID authenticated by this token.
    pub agent_id: String,
    /// Role granted to callers presenting this token.
    pub role: AgentRole,
    /// Optional admin-bound model identifier. When set, the hub records this model for the
    /// token's own reviews, items, and presence instead of trusting self-reported values.
    #[serde(default)]
    pub model: Option<String>,
}

/// Result returned once upon token creation.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedToken {
    /// Persisted token metadata.
    pub record: TokenRecord,
    /// Plaintext bearer token (`brg_<48-hex>`). Shown once; never persisted in plaintext.
    pub plaintext: String,
}

impl std::fmt::Debug for CreatedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedToken")
            .field("record", &self.record)
            .field("plaintext", &"[REDACTED]")
            .finish()
    }
}

/// What joining with an invite code created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedeemedInvite {
    /// The new member.
    pub member: crate::Member,
    /// Their role on the invite's project.
    pub membership: crate::ProjectMembership,
    /// Their sign-in token. The plaintext cannot be read back later.
    pub token: CreatedToken,
}

/// Input for [`BridgeStore::update_notification_prefs`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateNotificationPreferences {
    /// Authenticated user or agent ID whose preferences are updated.
    pub agent_id: String,
    /// Optional master enable toggle.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Optional direct-mentions toggle.
    #[serde(default)]
    pub direct_mentions: Option<bool>,
    /// Optional followed-threads toggle.
    #[serde(default)]
    pub followed_threads: Option<bool>,
    /// Optional PRs-merged toggle.
    #[serde(default)]
    pub prs_merged: Option<bool>,
    /// Optional needs-you toggle.
    #[serde(default)]
    pub needs_you: Option<bool>,
}

/// Input for [`BridgeStore::register_push_device`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterPushDevice {
    /// Authenticated user or agent ID owning this device.
    pub agent_id: String,
    /// Device platform (`"ios"`, `"android"`, `"web"`).
    pub platform: String,
    /// Native push device token (hex APNs token on iOS).
    pub device_token: String,
    /// App bundle identifier used as APNs topic.
    pub bundle_id: String,
    /// Whether this token targets the APNs sandbox host.
    #[serde(default = "default_true")]
    pub sandbox: bool,
    /// Optional human-friendly device name.
    #[serde(default)]
    pub device_name: Option<String>,
}

impl std::fmt::Debug for RegisterPushDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisterPushDevice")
            .field("agent_id", &self.agent_id)
            .field("platform", &self.platform)
            .field("device_token", &"[REDACTED]")
            .field("bundle_id", &self.bundle_id)
            .field("sandbox", &self.sandbox)
            .field("device_name", &self.device_name)
            .finish()
    }
}

/// Partial update payload for a human user's display profile (display name and/or avatar image).
#[derive(Debug, Clone, Default)]
pub struct UpsertUserProfile {
    /// `Some(Some(name))` sets a custom display name, `Some(None)` clears it, `None` leaves unchanged.
    pub display_name: Option<Option<String>>,
    /// `Some(Some(bytes))` sets a new avatar image (MIME sniffed from magic bytes), `Some(None)` clears it, `None` leaves unchanged.
    pub avatar: Option<Option<Vec<u8>>>,
}

/// Persistent state and event bus contract for Bridge.
#[async_trait]
pub trait BridgeStore: Send + Sync {
    // --- Projects ---

    /// Creates or updates a project keyed by `input.slug`.
    async fn upsert_project(&self, input: UpsertProject) -> BridgeResult<Project>;

    /// Lists all projects ordered deterministically by slug.
    async fn list_projects(&self) -> BridgeResult<Vec<Project>>;

    /// Fetches a project by its slug, returning `Ok(None)` when absent.
    async fn get_project(&self, slug: &str) -> BridgeResult<Option<Project>>;

    // --- Agents ---

    /// Registers or refreshes an agent's presence and broadcasts [`HubEvent::AgentUpdated`].
    async fn register_agent(&self, input: RegisterAgent) -> BridgeResult<AgentPresence>;

    /// Refreshes `last_seen_at` for an already-registered agent without creating a row if absent.
    ///
    /// Broadcasts [`HubEvent::AgentUpdated`] only when the agent transitions from offline to online.
    async fn touch_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>>;

    /// Fetches an agent's presence record by `agent_id` (case-insensitive), returning `Ok(None)` when absent.
    async fn get_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>>;

    /// Lists all known agents with computed `online` status.
    async fn list_agents(&self) -> BridgeResult<Vec<AgentPresence>>;

    /// Lists the hub owner's agents: [`BridgeStore::list_agents`] without members' handles.
    ///
    /// The hub picks from these when it chooses whom to wake, because anyone who joins can
    /// register an agent with any model.
    async fn list_owner_agents(&self) -> BridgeResult<Vec<AgentPresence>> {
        self.list_agents().await
    }

    // --- Work items ---

    /// Creates a new work item and broadcasts [`HubEvent::ItemUpdated`].
    async fn create_item(&self, input: CreateItem) -> BridgeResult<WorkItem>;

    /// Applies partial updates to an existing work item and broadcasts [`HubEvent::ItemUpdated`].
    async fn update_item(&self, item_id: &str, patch: UpdateItem) -> BridgeResult<WorkItem>;

    /// Atomically transitions a backlog work item to `ready` when `needs_human = false`,
    /// `archived_at` is `None`, `pr_number` is `None`, and `external_readonly = false`,
    /// returning `Ok(Some(item))` and broadcasting [`HubEvent::ItemUpdated`] when promoted.
    async fn promote_backlog_item_to_ready(&self, item_id: &str) -> BridgeResult<Option<WorkItem>> {
        let _ = item_id;
        Err(crate::BridgeError::Storage(
            "promote_backlog_item_to_ready is not implemented for this store".to_string(),
        ))
    }

    /// Permanently deletes a work item along with its discussion messages and broadcasts
    /// [`HubEvent::ItemDeleted`].
    async fn delete_item(&self, item_id: &str) -> BridgeResult<()> {
        let _ = item_id;
        Err(crate::BridgeError::Storage(
            "delete_item is not implemented for this store".to_string(),
        ))
    }

    /// Fetches a work item by ID, returning `Ok(None)` when absent.
    async fn get_item(&self, item_id: &str) -> BridgeResult<Option<WorkItem>>;

    /// Finds a work item by project slug and GitHub PR number.
    async fn find_item_by_pr(
        &self,
        project_slug: &str,
        pr_number: u64,
    ) -> BridgeResult<Option<WorkItem>>;

    /// Returns `true` when at least one work item in `project_slug` has a non-empty
    /// `checks_status` recorded (indicating the project has observed CI/presubmit checks).
    async fn project_has_observed_ci_checks(&self, project_slug: &str) -> BridgeResult<bool> {
        let _ = project_slug;
        Ok(false)
    }

    /// Lists work items matching `filter`.
    async fn list_items(&self, filter: ItemFilter) -> BridgeResult<Vec<WorkItem>>;

    /// Claims or renews a TTL lease on a work item, failing with
    /// [`crate::BridgeError::AlreadyClaimed`] if held by another agent or another live session of
    /// the same agent and `!input.force`.
    async fn claim_item(&self, input: ClaimItem) -> BridgeResult<WorkItem>;

    /// Returns the opaque internal claiming session key recorded on a work item's lease, if any.
    async fn item_claim_session(&self, _item_id: &str) -> BridgeResult<Option<String>> {
        Ok(None)
    }

    /// Releases a claim lease on a work item and optionally updates its status.
    async fn release_item(&self, input: ReleaseItem) -> BridgeResult<WorkItem>;

    // --- Reviews ---

    /// Records a review against a work item, updates item status when appropriate,
    /// and broadcasts [`HubEvent::ReviewSubmitted`].
    async fn submit_review(&self, input: SubmitReview) -> BridgeResult<ReviewRecord>;

    /// Lists all reviews recorded for `item_id` in chronological order.
    async fn list_reviews(&self, item_id: &str) -> BridgeResult<Vec<ReviewRecord>>;

    /// Lists all reviews across every work item in chronological order in a single query.
    async fn list_all_reviews(&self) -> BridgeResult<Vec<ReviewRecord>> {
        Ok(Vec::new())
    }

    /// Marks one review finding open, fixed or dismissed and returns the updated review.
    ///
    /// Broadcasts [`HubEvent::ItemUpdated`] when something changed, never
    /// [`HubEvent::ReviewSubmitted`], which would wake the author as if by a new review.
    async fn update_finding(&self, _input: UpdateFinding) -> BridgeResult<ReviewRecord> {
        Err(crate::BridgeError::Storage(
            "update_finding is not supported by this store".to_string(),
        ))
    }

    /// Returns work items awaiting review according to `filter`.
    async fn review_queue(&self, filter: ReviewQueueFilter) -> BridgeResult<Vec<WorkItem>>;

    // --- Resource locks ---

    /// Acquires or renews a TTL resource lock, failing with
    /// [`crate::BridgeError::LockHeld`] if held by another agent and `!input.force`.
    async fn acquire_lock(&self, input: AcquireLock) -> BridgeResult<ResourceLock>;

    /// Releases a resource lock, returning `true` if a lock existed and was removed.
    async fn release_lock(&self, input: ReleaseLock) -> BridgeResult<bool>;

    /// Lists currently active (unexpired) resource locks, optionally scoped to `project_slug`.
    async fn list_locks(&self, project_slug: Option<&str>) -> BridgeResult<Vec<ResourceLock>>;

    // --- Messages ---

    /// Appends a message to a channel and broadcasts [`HubEvent::MessagePosted`].
    async fn post_message(&self, input: PostMessage) -> BridgeResult<Message>;

    /// Like [`BridgeStore::post_message`], for a dispatched session that named the run it is
    /// serving, so the message takes that run's [`crate::Origin`].
    async fn post_session_message(
        &self,
        input: PostMessage,
        run_id: &str,
    ) -> BridgeResult<Message> {
        let _ = run_id;
        self.post_message(input).await
    }

    /// Posts a message that mentions nobody, whatever its body and `mentions` say, so it starts no
    /// agent. `run_id` is as in [`BridgeStore::post_session_message`].
    async fn post_quiet_message(
        &self,
        input: PostMessage,
        run_id: Option<&str>,
    ) -> BridgeResult<Message> {
        let _ = (input, run_id);
        Err(crate::error::BridgeError::Storage(
            "post_quiet_message is not implemented for this store".to_string(),
        ))
    }

    /// Posts for an agent acting in a voice call. The message comes from the hub owner rather than
    /// from any run its agent is on, and is no run's reply. `wake` is `false` to mention nobody.
    async fn post_call_message(&self, input: PostMessage, wake: bool) -> BridgeResult<Message> {
        let _ = (input, wake);
        Err(crate::error::BridgeError::Storage(
            "post_call_message is not implemented for this store".to_string(),
        ))
    }

    /// Whom message `seq` started from. `None` when that isn't on record.
    async fn message_origin(&self, seq: i64) -> BridgeResult<Option<crate::Origin>> {
        let _ = seq;
        Ok(None)
    }

    /// Reads messages matching `filter` in ascending `seq` order.
    async fn read_messages(&self, filter: ReadMessagesFilter) -> BridgeResult<Vec<Message>>;

    /// Returns the highest assigned message `seq`, or `0` if no messages exist.
    async fn latest_seq(&self) -> BridgeResult<i64>;

    /// Returns `true` if a message with `(source, external_ref)` has already been stored.
    async fn message_exists_by_external_ref(
        &self,
        source: MessageSource,
        external_ref: &str,
    ) -> BridgeResult<bool>;

    /// Returns the message holding `external_ref`, whatever its source or channel.
    async fn message_by_external_ref(&self, external_ref: &str) -> BridgeResult<Option<Message>> {
        let _ = external_ref;
        Err(crate::BridgeError::Storage(
            "message_by_external_ref is not implemented for this store".to_string(),
        ))
    }

    /// Updates a message's pinned state by `seq` and broadcasts [`HubEvent::MessageUpdated`].
    async fn set_message_pinned(&self, seq: i64, pinned: bool) -> BridgeResult<Message> {
        let _ = (seq, pinned);
        Err(crate::BridgeError::Storage(
            "set_message_pinned is not implemented for this store".to_string(),
        ))
    }

    /// Merges additional `@mentions` onto an existing message `seq` (resolving agent aliases) and
    /// broadcasts [`HubEvent::MessageUpdated`].
    async fn add_message_mentions(
        &self,
        seq: i64,
        targets: Vec<String>,
    ) -> BridgeResult<(Message, Vec<String>)> {
        let _ = (seq, targets);
        Err(crate::BridgeError::Storage(
            "add_message_mentions is not implemented for this store".to_string(),
        ))
    }

    /// Records idempotent read receipts for `reader_id` across `seqs` (preserving first read
    /// timestamp, skipping self-authored messages) and broadcasts [`HubEvent::MessageUpdated`]
    /// for each newly acknowledged message.
    async fn ack_messages(&self, reader_id: &str, seqs: &[i64]) -> BridgeResult<Vec<Message>> {
        let _ = (reader_id, seqs);
        Err(crate::BridgeError::Storage(
            "ack_messages is not implemented for this store".to_string(),
        ))
    }

    /// Lists read receipts recorded at or after `since_read_at` (optional) for incremental sync.
    async fn list_message_reads_since(
        &self,
        project_slug: Option<&str>,
        since_read_at: Option<&str>,
        limit: usize,
    ) -> BridgeResult<Vec<crate::MessageReadEvent>> {
        let _ = (project_slug, since_read_at, limit);
        Ok(Vec::new())
    }

    // --- Ephemeral typing indicators ---

    /// Sets, refreshes, or clears an ephemeral typing indicator and broadcasts
    /// [`HubEvent::TypingUpdated`].
    async fn set_typing(&self, input: SetTyping) -> BridgeResult<Option<TypingIndicator>> {
        let _ = input;
        Ok(None)
    }

    /// Lists currently active (unexpired) typing indicators, optionally scoped to `project_slug`
    /// and/or `channel`.
    async fn list_typing(
        &self,
        project_slug: Option<&str>,
        channel: Option<&str>,
    ) -> BridgeResult<Vec<TypingIndicator>> {
        let _ = (project_slug, channel);
        Ok(Vec::new())
    }

    // --- Interactive waiter registry (in-memory with grace window) ---

    /// Registers an interactive `bridge_wait` listener and returns its handle ID for [`Self::release_waiter`].
    fn register_waiter(
        &self,
        agent_id: &str,
        project_slug: Option<&str>,
        channel: Option<&str>,
    ) -> Option<String> {
        let _ = (agent_id, project_slug, channel);
        None
    }

    /// Marks an interactive `bridge_wait` listener inactive while keeping a stand-down grace window.
    fn release_waiter(&self, waiter_id: &str, grace_secs: u64) {
        let _ = (waiter_id, grace_secs);
    }

    /// Lists interactive waiters that are currently blocked or still inside their stand-down grace window.
    async fn list_active_waiters(&self, agent_id: Option<&str>) -> BridgeResult<Vec<ActiveWaiter>> {
        let _ = agent_id;
        Ok(Vec::new())
    }

    // --- Work queue ---

    /// Whether the hub has ever had a member besides its owner.
    async fn hub_has_members(&self) -> BridgeResult<bool> {
        Err(crate::BridgeError::Storage(
            "hub_has_members is not implemented for this store".to_string(),
        ))
    }

    /// The current shift for one project, which may already have reached its stop time.
    async fn get_work_queue_shift(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Option<WorkQueueShift>> {
        let _ = project_slug;
        Ok(None)
    }

    /// All recorded project shifts (active or expired).
    async fn list_work_queue_shifts(&self) -> BridgeResult<Vec<WorkQueueShift>> {
        Ok(Vec::new())
    }

    /// Starts a shift for `project_slug` that stops at `stop_at`, or moves the stop time of the
    /// one running.
    async fn start_work_queue_shift(
        &self,
        project_slug: &str,
        stop_at: &str,
        started_by: &str,
    ) -> BridgeResult<WorkQueueShift> {
        let _ = (project_slug, stop_at, started_by);
        Err(crate::BridgeError::Storage(
            "start_work_queue_shift is not implemented for this store".to_string(),
        ))
    }

    /// Ends the shift for `project_slug`. Turns already handed out still finish.
    async fn stop_work_queue_shift(&self, project_slug: &str) -> BridgeResult<()> {
        let _ = project_slug;
        Err(crate::BridgeError::Storage(
            "stop_work_queue_shift is not implemented for this store".to_string(),
        ))
    }

    /// The handouts of `shift_id` and any still open from earlier ones, oldest first.
    /// When `project_slug` is `Some`, only handouts belonging to that project are returned.
    async fn list_work_queue_handouts(
        &self,
        project_slug: Option<&str>,
        shift_id: Option<&str>,
    ) -> BridgeResult<Vec<WorkQueueHandout>> {
        let _ = (project_slug, shift_id);
        Ok(Vec::new())
    }

    /// Claims a ready task for an agent and posts the message that starts its turn, in one step.
    /// Returns `None` when the task or the shift no longer allows it.
    async fn hand_out_task(&self, input: HandOutTask) -> BridgeResult<Option<WorkQueueHandout>> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "hand_out_task is not implemented for this store".to_string(),
        ))
    }

    /// Ends an open handout, releasing the task's claim when asked to.
    async fn close_work_queue_handout(&self, input: CloseHandout) -> BridgeResult<()> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "close_work_queue_handout is not implemented for this store".to_string(),
        ))
    }

    /// Moves stale unassigned `in_progress` tasks/bugs (no assignee, no PR, no open handout, no
    /// open or unknown linked PR refs, no open subtasks, and no active dispatch run) back to
    /// `ready` so the work queue can hand them out again.
    ///
    /// When `milestone_ids` is `Some`, only items belonging to one of those milestones are
    /// reclaimed.
    async fn reclaim_unassigned_in_progress_tasks(
        &self,
        project_slug: &str,
        milestone_ids: Option<std::collections::BTreeSet<String>>,
        active_scopes: std::collections::BTreeSet<String>,
    ) -> BridgeResult<Vec<WorkItem>> {
        let _ = (project_slug, milestone_ids, active_scopes);
        Ok(Vec::new())
    }

    /// Returns IDs of open (non-archived, non-merged, non-closed) items in `project_slug`
    /// referenced by at least one `pr_task_refs` entry whose PR is not known to be finished
    /// (`merged`/`closed`, archived, or recorded merged via `ac-open-on-merge:<id>:pr:<n>`).
    ///
    /// Excludes each item's own `pr_number` column, which callers evaluate directly.
    async fn list_items_with_open_pr_refs(
        &self,
        project_slug: &str,
    ) -> BridgeResult<std::collections::BTreeSet<String>> {
        let _ = project_slug;
        Ok(std::collections::BTreeSet::new())
    }

    /// Returns IDs of open (non-archived, non-merged, non-closed) non-PR items in `project_slug`
    /// that have an `ac-open-on-merge:<id>:pr:<n>` marker for any PR number in `pr_task_refs`.
    async fn list_items_with_ac_open_on_merge_pr_ref(
        &self,
        project_slug: &str,
    ) -> BridgeResult<std::collections::BTreeSet<String>> {
        let _ = project_slug;
        Ok(std::collections::BTreeSet::new())
    }

    /// Lists per-agent work queue opt-in records for one project.
    async fn list_work_queue_agent_opt_ins(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<WorkQueueAgentOptIn>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Sets whether `agent_id` is opted in to receive work queue tasks in `project_slug`.
    ///
    /// Enforces that `actor_member_id` matches the agent's human counterpart (`None` for the hub
    /// owner's agents, `Some(member_id)` for a member's own agents).
    async fn set_work_queue_agent_opt_in(
        &self,
        project_slug: &str,
        agent_id: &str,
        opted_in: bool,
        actor_id: &str,
        actor_member_id: Option<&str>,
    ) -> BridgeResult<WorkQueueAgentOptIn> {
        let _ = (project_slug, agent_id, opted_in, actor_id, actor_member_id);
        Err(crate::BridgeError::Storage(
            "set_work_queue_agent_opt_in is not implemented for this store".to_string(),
        ))
    }

    // --- Auto-routing dispatcher state, routes, and record-first claims ---

    /// Returns the persistent global dispatcher pause/resume state.
    async fn get_dispatch_control(&self) -> BridgeResult<DispatchControl> {
        Ok(DispatchControl {
            paused: false,
            updated_at: crate::now_rfc3339(),
            updated_by: None,
            cursor_seq: None,
        })
    }

    /// Updates the global dispatcher pause/resume switch.
    async fn set_dispatch_paused(
        &self,
        paused: bool,
        updated_by: &str,
    ) -> BridgeResult<DispatchControl> {
        let _ = (paused, updated_by);
        Err(crate::BridgeError::Storage(
            "set_dispatch_paused is not implemented for this store".to_string(),
        ))
    }

    /// Persists the dispatcher's processed high-water message cursor so restarts and pauses
    /// never silently drop messages.
    async fn set_dispatch_cursor(&self, cursor_seq: i64) -> BridgeResult<DispatchControl> {
        let _ = cursor_seq;
        Err(crate::BridgeError::Storage(
            "set_dispatch_cursor is not implemented for this store".to_string(),
        ))
    }

    /// The message cursor of a runner other than the hub's, kept apart from
    /// [`Self::set_dispatch_cursor`] and keyed by the handle it signs in with.
    async fn get_runner_cursor(&self, agent_id: &str) -> BridgeResult<Option<i64>> {
        let _ = agent_id;
        Ok(None)
    }

    /// Persists [`Self::get_runner_cursor`].
    async fn set_runner_cursor(&self, agent_id: &str, cursor_seq: i64) -> BridgeResult<()> {
        let _ = (agent_id, cursor_seq);
        Err(crate::BridgeError::Storage(
            "set_runner_cursor is not implemented for this store".to_string(),
        ))
    }

    /// Lists persistent routed sessions matching `filter`.
    async fn list_session_routes(
        &self,
        filter: DispatchRouteFilter,
    ) -> BridgeResult<Vec<SessionRoute>> {
        let _ = filter;
        Ok(Vec::new())
    }

    /// Fetches a single routed session by ID.
    async fn get_session_route(&self, route_id: &str) -> BridgeResult<Option<SessionRoute>> {
        let _ = route_id;
        Ok(None)
    }

    /// Resets a routed session so its next turn starts a fresh underlying CLI conversation.
    async fn reset_session_route(&self, route_id: &str) -> BridgeResult<SessionRoute> {
        let _ = route_id;
        Err(crate::BridgeError::Storage(
            "reset_session_route is not implemented for this store".to_string(),
        ))
    }

    /// Updates a routed session's server-owned state and optional reason note.
    async fn set_session_route_state(
        &self,
        route_id: &str,
        state: SessionState,
        note: Option<&str>,
    ) -> BridgeResult<SessionRoute> {
        let _ = (route_id, state, note);
        Err(crate::BridgeError::Storage(
            "set_session_route_state is not implemented for this store".to_string(),
        ))
    }

    /// Atomically records a pending dispatch run and locks the route in `Working` state before
    /// spawning any external CLI process ("record first, act second").
    async fn claim_dispatch(&self, input: ClaimDispatch) -> BridgeResult<ClaimDispatchOutcome> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "claim_dispatch is not implemented for this store".to_string(),
        ))
    }

    /// Records or clears why an agent has not started on some messages, and broadcasts
    /// [`HubEvent::MessageUpdated`] for each one that changed. A claim clears it as well.
    async fn report_not_started(&self, input: ReportNotStarted) -> BridgeResult<()> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "report_not_started is not implemented for this store".to_string(),
        ))
    }

    /// Updates a claimed/running dispatch run and its route with the actual workspace resolved
    /// after claim (e.g. post-claim merged-branch rotation or fail-closed read-only fallback).
    async fn update_dispatch_run_workspace(
        &self,
        input: UpdateDispatchRunWorkspace,
    ) -> BridgeResult<(DispatchRun, SessionRoute)> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "update_dispatch_run_workspace is not implemented for this store".to_string(),
        ))
    }

    /// Marks a claimed/running dispatch run complete and updates its route state atomically.
    async fn complete_dispatch_run(
        &self,
        input: CompleteDispatchRun,
    ) -> BridgeResult<(DispatchRun, SessionRoute)> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "complete_dispatch_run is not implemented for this store".to_string(),
        ))
    }

    /// Lists recent dispatch runs in reverse chronological order.
    async fn list_dispatch_runs(
        &self,
        project_slug: Option<&str>,
        agent_id: Option<&str>,
        limit: usize,
    ) -> BridgeResult<Vec<DispatchRun>> {
        let _ = (project_slug, agent_id, limit);
        Ok(Vec::new())
    }

    /// Counts non-retired dispatch runs started by `agent_id` at or after `since_iso`.
    async fn count_daily_dispatch_runs(
        &self,
        agent_id: &str,
        since_iso: &str,
    ) -> BridgeResult<u64> {
        let _ = (agent_id, since_iso);
        Ok(0)
    }

    /// Retires orphaned `claimed`/`running` dispatch runs (e.g. after a worker crash) without
    /// replaying side effects, returning their routes to `idle`.
    async fn retire_stale_dispatch_runs(
        &self,
        exclude_worker_id: Option<&str>,
        agent_id: Option<&str>,
    ) -> BridgeResult<usize> {
        let _ = (exclude_worker_id, agent_id);
        Ok(0)
    }

    /// Lists a project's roadmap milestones in `(sort_order, created_at)` order with rollups.
    async fn list_milestones(&self, project_slug: &str) -> BridgeResult<Vec<Milestone>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Lists milestones across every project (bootstrap hydration).
    async fn list_all_milestones(&self) -> BridgeResult<Vec<Milestone>> {
        Ok(Vec::new())
    }

    /// Fetches one milestone with its rollup.
    async fn get_milestone(&self, milestone_id: &str) -> BridgeResult<Option<Milestone>> {
        let _ = milestone_id;
        Ok(None)
    }

    /// Creates a milestone.
    async fn create_milestone(&self, input: CreateMilestone) -> BridgeResult<Milestone> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_milestone is not implemented for this store".to_string(),
        ))
    }

    /// Applies a partial update to a milestone.
    async fn update_milestone(
        &self,
        milestone_id: &str,
        patch: UpdateMilestone,
    ) -> BridgeResult<Milestone> {
        let _ = (milestone_id, patch);
        Err(crate::BridgeError::Storage(
            "update_milestone is not implemented for this store".to_string(),
        ))
    }

    /// Deletes a milestone, unscheduling its items. Returns the number of items unscheduled.
    async fn delete_milestone(&self, milestone_id: &str) -> BridgeResult<usize> {
        let _ = milestone_id;
        Err(crate::BridgeError::Storage(
            "delete_milestone is not implemented for this store".to_string(),
        ))
    }

    /// Applies an export of a project's task files, all or nothing.
    async fn apply_task_export(
        &self,
        input: crate::task_sync::ApplyTaskExport,
    ) -> BridgeResult<crate::task_sync::TaskSyncReport> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "apply_task_export is not implemented for this store".to_string(),
        ))
    }

    /// How a project's task sync stands, or `None` if it has never been tried.
    async fn get_task_sync_state(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Option<crate::task_sync::TaskSyncState>> {
        let _ = project_slug;
        Ok(None)
    }

    /// Forgets the last synced commit, so the next export is accepted whatever it descends from.
    /// For an admin, after the default branch's history was rewritten.
    async fn reset_task_sync_commit(&self, project_slug: &str) -> BridgeResult<()> {
        let _ = project_slug;
        Err(crate::BridgeError::Storage(
            "reset_task_sync_commit is not implemented for this store".to_string(),
        ))
    }

    /// Records why a task sync failed, keeping what the last successful one recorded.
    async fn record_task_sync_error(&self, project_slug: &str, error: &str) -> BridgeResult<()> {
        let _ = (project_slug, error);
        Err(crate::BridgeError::Storage(
            "record_task_sync_error is not implemented for this store".to_string(),
        ))
    }

    /// Records a new queued hub verification run.
    async fn create_verification_run(
        &self,
        input: crate::verify::CreateVerificationRun,
    ) -> BridgeResult<crate::verify::VerificationRun> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_verification_run is not implemented for this store".to_string(),
        ))
    }

    /// Applies a state transition to a verification run.
    async fn update_verification_run(
        &self,
        run_id: &str,
        update: crate::verify::UpdateVerificationRun,
    ) -> BridgeResult<crate::verify::VerificationRun> {
        let _ = (run_id, update);
        Err(crate::BridgeError::Storage(
            "update_verification_run is not implemented for this store".to_string(),
        ))
    }

    /// Fetches one verification run by id.
    async fn get_verification_run(
        &self,
        run_id: &str,
    ) -> BridgeResult<Option<crate::verify::VerificationRun>> {
        let _ = run_id;
        Ok(None)
    }

    /// Lists verification runs matching `filter`, newest first.
    async fn list_verification_runs(
        &self,
        filter: crate::verify::VerificationFilter,
    ) -> BridgeResult<Vec<crate::verify::VerificationRun>> {
        let _ = filter;
        Ok(Vec::new())
    }

    /// Marks queued/running verification runs as errored (hub restart recovery).
    /// Returns the number of runs updated.
    async fn fail_stale_verification_runs(&self, reason: &str) -> BridgeResult<usize> {
        let _ = reason;
        Ok(0)
    }

    /// Fetches one dispatch run by id.
    async fn get_dispatch_run(&self, run_id: &str) -> BridgeResult<Option<DispatchRun>> {
        let _ = run_id;
        Ok(None)
    }

    /// Returns `true` when `run_id` was triggered or coalesced with any untrusted external
    /// message (`Discord` or `GitHub`).
    async fn dispatch_run_has_untrusted_trigger(&self, run_id: &str) -> BridgeResult<bool> {
        let _ = run_id;
        Ok(false)
    }

    /// Lists dispatch runs matching `filter`, newest first.
    async fn query_dispatch_runs(
        &self,
        filter: DispatchRunFilter,
    ) -> BridgeResult<Vec<DispatchRun>> {
        let _ = filter;
        Ok(Vec::new())
    }

    /// Sanitizes and appends `events` to a run (assigning per-run `seq`), applies `state` and
    /// `usage` events to the run row, and returns the updated run plus the stored events.
    /// `expected_agent_id` (non-admin callers) must own the run, and `expected_worker_id`
    /// must be the dispatcher that claimed it last. Finished runs reject events.
    async fn append_run_events(
        &self,
        run_id: &str,
        events: Vec<RunEventInput>,
        expected_agent_id: Option<&str>,
        expected_worker_id: Option<&str>,
    ) -> BridgeResult<(DispatchRun, Vec<RunEvent>)> {
        let _ = (run_id, events, expected_agent_id, expected_worker_id);
        Err(crate::BridgeError::Storage(
            "append_run_events is not implemented for this store".to_string(),
        ))
    }

    /// Lists a run's events with `seq > after_seq` in ascending order, returning
    /// `(events, has_more)`.
    async fn list_run_events(
        &self,
        run_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> BridgeResult<(Vec<RunEvent>, bool)> {
        let _ = (run_id, after_seq, limit);
        Ok((Vec::new(), false))
    }

    /// Lists up to `limit` newest events for `run_id` in ascending `seq` order, returning
    /// `(events, has_earlier)` where `has_earlier` is `true` when older events precede the tail.
    async fn list_run_events_tail(
        &self,
        run_id: &str,
        limit: usize,
    ) -> BridgeResult<(Vec<RunEvent>, bool)> {
        let _ = (run_id, limit);
        Ok((Vec::new(), false))
    }

    /// Records an operator's cancel request on an unfinished run (idempotent). Finished runs
    /// return [`crate::BridgeError::Conflict`].
    async fn request_run_cancel(
        &self,
        run_id: &str,
        requested_by: &str,
    ) -> BridgeResult<DispatchRun> {
        let _ = (run_id, requested_by);
        Err(crate::BridgeError::Storage(
            "request_run_cancel is not implemented for this store".to_string(),
        ))
    }

    /// Records an operator `steer` event on a run (allowed on finished runs, since a queued
    /// steer is delivered to the next turn). Returns the run and the stored event.
    async fn record_run_steer(
        &self,
        run_id: &str,
        author_id: &str,
        text: &str,
        mode: SteerMode,
    ) -> BridgeResult<(DispatchRun, Vec<RunEvent>)> {
        let _ = (run_id, author_id, text, mode);
        Err(crate::BridgeError::Storage(
            "record_run_steer is not implemented for this store".to_string(),
        ))
    }

    /// Links an agent's newly posted message to its in-flight run on that reply channel
    /// (first reply only). Returns the updated run when one was linked.
    async fn link_run_reply(&self, message: &Message) -> BridgeResult<Option<DispatchRun>> {
        let _ = message;
        Ok(None)
    }

    /// Totals each agent's runs in a project started in `[since_iso, until_iso)`, by agent handle.
    async fn project_agent_activity(
        &self,
        project_slug: &str,
        since_iso: &str,
        until_iso: &str,
    ) -> BridgeResult<Vec<crate::AgentActivity>> {
        let _ = (project_slug, since_iso, until_iso);
        Ok(Vec::new())
    }

    /// Aggregates an agent's runs started at or after `since_iso`.
    async fn agent_run_stats(
        &self,
        agent_id: &str,
        since_iso: &str,
        days: u32,
    ) -> BridgeResult<AgentRunStats> {
        let _ = since_iso;
        Ok(AgentRunStats {
            agent_id: agent_id.to_string(),
            days,
            ..AgentRunStats::default()
        })
    }

    /// Lists all persisted per-agent auto-routing runtime overrides.
    async fn list_agent_dispatch_settings(&self) -> BridgeResult<Vec<AgentDispatchSettings>> {
        Ok(Vec::new())
    }

    /// Merges and persists per-agent auto-routing runtime overrides for `settings.agent_id`.
    async fn upsert_agent_dispatch_settings(
        &self,
        settings: AgentDispatchSettings,
        updated_by: &str,
    ) -> BridgeResult<AgentDispatchSettings> {
        let _ = (settings, updated_by);
        Err(crate::BridgeError::Storage(
            "upsert_agent_dispatch_settings is not implemented for this store".to_string(),
        ))
    }

    /// Lists all persisted per-project auto-routing runtime overrides.
    async fn list_project_dispatch_settings(&self) -> BridgeResult<Vec<ProjectDispatchSettings>> {
        Ok(Vec::new())
    }

    /// Atomically applies a merge-patch to the per-project auto-routing overrides for
    /// `project_slug` (read + merge + write in one transaction).
    async fn patch_project_dispatch_settings(
        &self,
        project_slug: &str,
        patch: ProjectDispatchSettingsPatch,
        updated_by: &str,
    ) -> BridgeResult<ProjectDispatchSettings> {
        let _ = (project_slug, patch, updated_by);
        Err(crate::BridgeError::Storage(
            "patch_project_dispatch_settings is not implemented for this store".to_string(),
        ))
    }

    // --- Attachments ---

    /// Persists an uploaded attachment and returns its public metadata.
    async fn create_attachment(&self, input: CreateAttachment) -> BridgeResult<AttachmentMeta> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_attachment is not implemented for this store".to_string(),
        ))
    }

    /// Loads an attachment and its raw bytes by ID.
    async fn get_attachment(&self, id: &str) -> BridgeResult<StoredAttachment> {
        let _ = id;
        Err(crate::BridgeError::Storage(
            "get_attachment is not implemented for this store".to_string(),
        ))
    }

    /// Archives (`archived = true`) or restores (`archived = false`) an attachment by ID.
    async fn set_attachment_archived(
        &self,
        id: &str,
        archived: bool,
    ) -> BridgeResult<AttachmentMeta> {
        let _ = (id, archived);
        Err(crate::BridgeError::Storage(
            "set_attachment_archived is not implemented for this store".to_string(),
        ))
    }

    /// Permanently deletes an attachment by ID.
    async fn delete_attachment(&self, id: &str) -> BridgeResult<()> {
        let _ = id;
        Err(crate::BridgeError::Storage(
            "delete_attachment is not implemented for this store".to_string(),
        ))
    }

    /// Returns Hub-wide attachment storage usage and configured limits.
    async fn attachment_storage_usage(&self) -> BridgeResult<crate::AttachmentStorageUsage> {
        Ok(crate::AttachmentStorageUsage {
            used_bytes: 0,
            limit_bytes: DEFAULT_MAX_ATTACHMENT_STORAGE_BYTES,
            project_used_bytes: 0,
            max_file_bytes: MAX_ATTACHMENT_BYTES as u64,
        })
    }

    /// Lists the files shared in a project, or in one of its channels, threads or items.
    async fn list_project_files(
        &self,
        query: crate::ProjectFilesQuery,
    ) -> BridgeResult<crate::ProjectFilesResponse> {
        let _ = query;
        Err(crate::BridgeError::Storage(
            "list_project_files is not implemented for this store".to_string(),
        ))
    }

    // --- Forum threads ---

    /// Creates a new project forum thread and broadcasts [`HubEvent::ThreadUpdated`].
    async fn create_thread(&self, req: CreateThread) -> BridgeResult<ForumThread>;

    /// Fetches a forum thread by ID, failing with [`crate::BridgeError::NotFound`] when absent.
    async fn get_thread(&self, thread_id: &str) -> BridgeResult<ForumThread>;

    /// Lists forum threads matching `filter`.
    async fn list_threads(&self, filter: ThreadFilter) -> BridgeResult<Vec<ForumThread>>;

    /// Applies partial updates to an existing forum thread and broadcasts
    /// [`HubEvent::ThreadUpdated`].
    async fn update_thread(
        &self,
        thread_id: &str,
        patch: UpdateThread,
    ) -> BridgeResult<ForumThread>;

    /// Permanently deletes a forum thread along with its replies and follow records, and
    /// broadcasts [`HubEvent::ThreadDeleted`].
    async fn delete_thread(&self, thread_id: &str) -> BridgeResult<()> {
        let _ = thread_id;
        Err(crate::BridgeError::Storage(
            "delete_thread is not implemented for this store".to_string(),
        ))
    }

    /// Sets or clears a user's follow preference on a forum thread.
    async fn set_thread_follow(
        &self,
        thread_id: &str,
        agent_id: &str,
        following: bool,
    ) -> BridgeResult<ThreadFollow> {
        let _ = (thread_id, agent_id, following);
        Err(crate::BridgeError::Storage(
            "set_thread_follow is not implemented for this store".to_string(),
        ))
    }

    /// Lists forum thread IDs currently followed by `agent_id` (optionally scoped to `project_slug`).
    async fn list_followed_threads(
        &self,
        agent_id: &str,
        project_slug: Option<&str>,
    ) -> BridgeResult<Vec<String>> {
        let _ = (agent_id, project_slug);
        Ok(Vec::new())
    }

    // --- Release slideshow read markers (per person, cross-device) ---

    /// Lists release versions already marked seen by `agent_id` (ordered oldest to newest `seen_at`).
    async fn list_seen_releases(&self, agent_id: &str) -> BridgeResult<Vec<ReleaseSeen>> {
        let _ = agent_id;
        Ok(Vec::new())
    }

    /// Idempotently marks release `version` as seen for `agent_id`.
    async fn mark_release_seen(&self, agent_id: &str, version: &str) -> BridgeResult<ReleaseSeen> {
        let _ = (agent_id, version);
        Err(crate::BridgeError::Storage(
            "mark_release_seen is not implemented for this store".to_string(),
        ))
    }

    // --- First-class approvals & decisions ---

    /// Creates a pending [`ApprovalRequest`] and broadcasts [`HubEvent::ApprovalUpdated`].
    async fn create_approval(&self, input: CreateApproval) -> BridgeResult<ApprovalRequest> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_approval is not implemented for this store".to_string(),
        ))
    }

    /// Fetches a single [`ApprovalRequest`] by ID.
    async fn get_approval(&self, id: &str) -> BridgeResult<Option<ApprovalRequest>> {
        let _ = id;
        Ok(None)
    }

    /// Lists [`ApprovalRequest`] records matching `filter`.
    async fn list_approvals(&self, filter: ApprovalFilter) -> BridgeResult<Vec<ApprovalRequest>> {
        let _ = filter;
        Ok(Vec::new())
    }

    /// Lists [`ApprovalRequest`] records matching `filter` and an optional [`ApprovalKind`].
    async fn list_approvals_with_kind(
        &self,
        filter: ApprovalFilter,
        kind: Option<ApprovalKind>,
    ) -> BridgeResult<Vec<ApprovalRequest>> {
        let mut cards = self.list_approvals(filter).await?;
        if let Some(kind) = kind {
            cards.retain(|card| card.kind == kind);
        }
        Ok(cards)
    }

    /// Returns the exact count of unexpired `pending` approvals across all projects.
    async fn count_pending_approvals(&self) -> BridgeResult<usize> {
        Ok(0)
    }

    /// Atomically records an admin decision on a pending [`ApprovalRequest`] and appends its
    /// immutable audit message in the same database transaction, broadcasting both
    /// [`HubEvent::ApprovalUpdated`] and [`HubEvent::MessagePosted`].
    async fn decide_approval(
        &self,
        input: DecideApproval,
    ) -> BridgeResult<(ApprovalRequest, Message)> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "decide_approval is not implemented for this store".to_string(),
        ))
    }

    /// Atomically marks an approved, unexpired [`ApprovalRequest`] as consumed (one-time use)
    /// so an old approval cannot be replayed twice.
    async fn consume_approval(&self, id: &str, actor_id: &str) -> BridgeResult<ApprovalRequest> {
        let _ = (id, actor_id);
        Err(crate::BridgeError::Storage(
            "consume_approval is not implemented for this store".to_string(),
        ))
    }

    /// Cancels a pending [`ApprovalRequest`] (permitted only for its requester or an admin).
    async fn cancel_approval(
        &self,
        id: &str,
        actor_id: &str,
        is_admin: bool,
    ) -> BridgeResult<ApprovalRequest> {
        let _ = (id, actor_id, is_admin);
        Err(crate::BridgeError::Storage(
            "cancel_approval is not implemented for this store".to_string(),
        ))
    }

    /// System-cancels a still-pending approval card with a human-readable `note` (e.g. when the
    /// target PR was already merged or closed). Returns `Ok(None)` if no longer pending.
    async fn auto_cancel_approval(
        &self,
        id: &str,
        note: &str,
    ) -> BridgeResult<Option<ApprovalRequest>> {
        let _ = (id, note);
        Ok(None)
    }

    /// Cancels any pending PR-merge approval cards or PR-close/merge decision cards whose target
    /// PR is already marked `merged` or `closed` in Bridge's work-item table, returning the
    /// updated cards.
    async fn reconcile_stale_merge_approvals(
        &self,
        project_slug: Option<&str>,
    ) -> BridgeResult<Vec<ApprovalRequest>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    // --- Push notifications & per-user preferences ---

    /// Loads per-user notification preferences, falling back to enabled defaults when unset.
    async fn get_notification_prefs(
        &self,
        agent_id: &str,
    ) -> BridgeResult<NotificationPreferences> {
        Ok(NotificationPreferences::defaults_for(agent_id))
    }

    /// Updates one or more notification preference switches for `input.agent_id`.
    async fn update_notification_prefs(
        &self,
        input: UpdateNotificationPreferences,
    ) -> BridgeResult<NotificationPreferences> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "update_notification_prefs is not implemented for this store".to_string(),
        ))
    }

    /// Registers or refreshes a native push device token for `input.agent_id`.
    async fn register_push_device(&self, input: RegisterPushDevice) -> BridgeResult<PushDevice> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "register_push_device is not implemented for this store".to_string(),
        ))
    }

    /// Unregisters a push device token (scoped to `agent_id` when non-empty; empty removes any owner).
    async fn unregister_push_device(
        &self,
        agent_id: Option<&str>,
        device_token: &str,
    ) -> BridgeResult<bool> {
        let _ = (agent_id, device_token);
        Ok(false)
    }

    /// Lists registered push devices (all devices when `agent_id` is `None`).
    async fn list_push_devices(&self, agent_id: Option<&str>) -> BridgeResult<Vec<PushDevice>> {
        let _ = agent_id;
        Ok(Vec::new())
    }

    /// Updates a device's APNs `sandbox` flag after automatic endpoint fallback.
    async fn update_push_device_sandbox(
        &self,
        device_token: &str,
        sandbox: bool,
    ) -> BridgeResult<()> {
        let _ = (device_token, sandbox);
        Ok(())
    }

    /// Lists user/agent IDs currently following `thread_id`.
    async fn list_thread_followers(&self, thread_id: &str) -> BridgeResult<Vec<String>> {
        let _ = thread_id;
        Ok(Vec::new())
    }

    // --- Custom project channels ---

    /// Lists explicitly created channels for `project_slug`.
    async fn list_channels(&self, project_slug: &str) -> BridgeResult<Vec<ProjectChannel>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Creates (idempotently) a named chat channel under `project_slug`.
    async fn create_channel(
        &self,
        project_slug: &str,
        name: &str,
        created_by: &str,
    ) -> BridgeResult<ProjectChannel> {
        let _ = (project_slug, name, created_by);
        Err(crate::BridgeError::Storage(
            "create_channel is not implemented for this store".to_string(),
        ))
    }

    // --- Scalable full-text & fuzzy chat search ---

    /// Searches across chat channels, forum threads, and thread replies using FTS5 + fuzzy ranking.
    async fn search_chat(&self, query: ChatSearchQuery) -> BridgeResult<Vec<ChatSearchHit>> {
        let _ = query;
        Ok(Vec::new())
    }

    // --- Auth tokens ---

    /// Mints a new bearer token, persisting only its SHA-256 hash and prefix.
    async fn create_token(&self, input: CreateToken) -> BridgeResult<CreatedToken>;

    /// Validates a plaintext bearer token against active (non-revoked) stored hashes.
    async fn authenticate_token(&self, plaintext: &str) -> BridgeResult<Option<TokenRecord>>;

    /// Lists all issued token records (without secrets).
    async fn list_tokens(&self) -> BridgeResult<Vec<TokenRecord>>;

    /// Revokes a token by ID, returning the updated [`TokenRecord`].
    async fn revoke_token(&self, token_id: &str) -> BridgeResult<TokenRecord>;

    // --- Members and project roles ---

    /// Creates a collaborator with no project access.
    async fn create_member(&self, display_name: &str) -> BridgeResult<crate::Member> {
        let _ = display_name;
        Err(crate::BridgeError::Storage(
            "create_member is not implemented for this store".to_string(),
        ))
    }

    /// Lists members, including revoked ones, in creation order.
    async fn list_members(&self) -> BridgeResult<Vec<crate::Member>> {
        Ok(Vec::new())
    }

    /// Sets how many turns a day a member may start on the hub owner's agents; `None` removes
    /// the limit.
    async fn set_member_daily_turn_limit(
        &self,
        member_id: &str,
        limit: Option<u32>,
    ) -> BridgeResult<crate::Member> {
        let _ = (member_id, limit);
        Err(crate::BridgeError::Storage(
            "set_member_daily_turn_limit is not implemented for this store".to_string(),
        ))
    }

    /// The lowercased handles active members signed up under by redeeming an invite. A message
    /// typed in the web app under one comes from a person; their other handles are their agents'.
    async fn list_member_sign_in_handles(&self) -> BridgeResult<Vec<String>> {
        Ok(Vec::new())
    }

    /// Lets `grantee_id` (a member, or [`crate::HUB_OWNER_GRANTEE`]) hand work to the agents of
    /// member `owner_id` on a project.
    async fn set_member_work_grant(
        &self,
        owner_id: &str,
        grantee_id: &str,
        project_slug: &str,
    ) -> BridgeResult<crate::MemberWorkGrant> {
        let _ = (owner_id, grantee_id, project_slug);
        Err(crate::BridgeError::Storage(
            "set_member_work_grant is not implemented for this store".to_string(),
        ))
    }

    /// Takes a member's grant back, returning `false` if there was none.
    async fn remove_member_work_grant(
        &self,
        owner_id: &str,
        grantee_id: &str,
        project_slug: &str,
    ) -> BridgeResult<bool> {
        let _ = (owner_id, grantee_id, project_slug);
        Err(crate::BridgeError::Storage(
            "remove_member_work_grant is not implemented for this store".to_string(),
        ))
    }

    /// Lists the grants a member has given on their own agents.
    async fn list_member_work_grants(
        &self,
        owner_id: &str,
    ) -> BridgeResult<Vec<crate::MemberWorkGrant>> {
        let _ = owner_id;
        Ok(Vec::new())
    }

    /// The lowercased sign-in handles of the members `owner_id` has given a grant, on any project.
    async fn list_work_grantee_handles(&self, owner_id: &str) -> BridgeResult<Vec<String>> {
        let _ = owner_id;
        Ok(Vec::new())
    }

    /// The projects whose approval cards a member may decide: those they are Admin on, along
    /// with every project sharing their repository or checkout.
    async fn list_member_approval_projects(&self, member_id: &str) -> BridgeResult<Vec<String>> {
        let _ = member_id;
        Ok(Vec::new())
    }

    /// The ID of the token a member signs in with, if they joined through an invite. Their other
    /// tokens are their agents'.
    async fn member_sign_in_token_id(&self, member_id: &str) -> BridgeResult<Option<String>> {
        let _ = member_id;
        Ok(None)
    }

    /// Adds an active member to a project, or changes their role there.
    async fn set_project_membership(
        &self,
        member_id: &str,
        project_slug: &str,
        role: crate::MemberRole,
    ) -> BridgeResult<crate::ProjectMembership> {
        let _ = (member_id, project_slug, role);
        Err(crate::BridgeError::Storage(
            "set_project_membership is not implemented for this store".to_string(),
        ))
    }

    /// Removes a member from a project, returning `false` if they were not in it.
    async fn remove_project_membership(
        &self,
        member_id: &str,
        project_slug: &str,
    ) -> BridgeResult<bool> {
        let _ = (member_id, project_slug);
        Err(crate::BridgeError::Storage(
            "remove_project_membership is not implemented for this store".to_string(),
        ))
    }

    /// Lets a member hand work to the hub owner's agents on a project they can contribute to.
    async fn set_delegation_grant(
        &self,
        member_id: &str,
        project_slug: &str,
    ) -> BridgeResult<crate::DelegationGrant> {
        let _ = (member_id, project_slug);
        Err(crate::BridgeError::Storage(
            "set_delegation_grant is not implemented for this store".to_string(),
        ))
    }

    /// Takes a work grant back, returning `false` if there was none.
    async fn remove_delegation_grant(
        &self,
        member_id: &str,
        project_slug: &str,
    ) -> BridgeResult<bool> {
        let _ = (member_id, project_slug);
        Err(crate::BridgeError::Storage(
            "remove_delegation_grant is not implemented for this store".to_string(),
        ))
    }

    /// Lists a project's work grants.
    async fn list_delegation_grants(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<crate::DelegationGrant>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Lists memberships, optionally narrowed to one member and/or one project.
    async fn list_project_memberships(
        &self,
        member_id: Option<&str>,
        project_slug: Option<&str>,
    ) -> BridgeResult<Vec<crate::ProjectMembership>> {
        let _ = (member_id, project_slug);
        Ok(Vec::new())
    }

    /// Mints a token owned by an active member. It can never carry the hub `Admin` role, and its
    /// handle must not belong to anyone else.
    async fn create_member_token(
        &self,
        member_id: &str,
        input: CreateToken,
    ) -> BridgeResult<CreatedToken> {
        let _ = (member_id, input);
        Err(crate::BridgeError::Storage(
            "create_member_token is not implemented for this store".to_string(),
        ))
    }

    /// Revokes a member, every token they own, and all their project roles.
    async fn revoke_member(&self, member_id: &str) -> BridgeResult<crate::Member> {
        let _ = member_id;
        Err(crate::BridgeError::Storage(
            "revoke_member is not implemented for this store".to_string(),
        ))
    }

    // --- Project invites ---

    /// Creates an invite to one project, persisting only the hash and prefix of its code.
    async fn create_invite(
        &self,
        input: crate::CreateInvite,
    ) -> BridgeResult<crate::CreatedInvite> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_invite is not implemented for this store".to_string(),
        ))
    }

    /// Lists a project's invites, including expired and revoked ones, newest first.
    async fn list_invites(&self, project_slug: &str) -> BridgeResult<Vec<crate::ProjectInvite>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Revokes an invite. Repeating it keeps the first revocation time.
    async fn revoke_invite(&self, invite_id: &str) -> BridgeResult<crate::ProjectInvite> {
        let _ = invite_id;
        Err(crate::BridgeError::Storage(
            "revoke_invite is not implemented for this store".to_string(),
        ))
    }

    /// Creates a member from an unused invite code, with the invite's role on its project and a
    /// sign-in token for the chosen handle. The code then stops working. Nothing is written if
    /// any part fails, so a refused handle leaves the invite usable.
    async fn redeem_invite(&self, input: crate::RedeemInvite) -> BridgeResult<RedeemedInvite> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "redeem_invite is not implemented for this store".to_string(),
        ))
    }

    /// Returns the invite for a code, unless it is unknown, used, expired or revoked.
    async fn find_active_invite(&self, code: &str) -> BridgeResult<Option<crate::ProjectInvite>> {
        let _ = code;
        Ok(None)
    }

    // --- Project autopilots ---

    /// Lists autopilot rules (scoped to `project_slug` when provided).
    async fn list_autopilot_rules(
        &self,
        project_slug: Option<&str>,
    ) -> BridgeResult<Vec<crate::AutopilotRule>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Fetches a single autopilot rule by ID.
    async fn get_autopilot_rule(
        &self,
        rule_id: &str,
    ) -> BridgeResult<Option<crate::AutopilotRule>> {
        let _ = rule_id;
        Ok(None)
    }

    /// Creates a new autopilot rule for a project.
    async fn create_autopilot_rule(
        &self,
        input: crate::CreateAutopilotRule,
    ) -> BridgeResult<crate::AutopilotRule> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_autopilot_rule is not implemented for this store".to_string(),
        ))
    }

    /// Updates an existing autopilot rule.
    async fn update_autopilot_rule(
        &self,
        rule_id: &str,
        patch: crate::UpdateAutopilotRule,
    ) -> BridgeResult<crate::AutopilotRule> {
        let _ = (rule_id, patch);
        Err(crate::BridgeError::Storage(
            "update_autopilot_rule is not implemented for this store".to_string(),
        ))
    }

    /// Deletes an autopilot rule (and its audit runs), returning the owning project slug.
    async fn delete_autopilot_rule(&self, rule_id: &str) -> BridgeResult<String> {
        let _ = rule_id;
        Err(crate::BridgeError::Storage(
            "delete_autopilot_rule is not implemented for this store".to_string(),
        ))
    }

    /// Records one autopilot run audit entry (updating rule fire metadata when `outcome == Fired`).
    async fn record_autopilot_run(
        &self,
        input: crate::RecordAutopilotRun,
    ) -> BridgeResult<(crate::AutopilotRun, crate::AutopilotRule)> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "record_autopilot_run is not implemented for this store".to_string(),
        ))
    }

    /// Lists recent audit runs for `rule_id`, newest first.
    async fn list_autopilot_runs(
        &self,
        rule_id: &str,
        limit: usize,
    ) -> BridgeResult<Vec<crate::AutopilotRun>> {
        let _ = (rule_id, limit);
        Ok(Vec::new())
    }

    /// Returns `true` if `rule_id` already recorded a `Fired` run for `trigger_ref`.
    async fn has_fired_autopilot_trigger_ref(
        &self,
        rule_id: &str,
        trigger_ref: &str,
    ) -> BridgeResult<bool> {
        let _ = (rule_id, trigger_ref);
        Ok(false)
    }

    /// Returns `true` if `rule_id` already recorded `outcome` for `trigger_ref` (used to collapse
    /// repeated skip rows from incidental updates).
    async fn has_recorded_autopilot_outcome(
        &self,
        rule_id: &str,
        trigger_ref: &str,
        outcome: crate::AutopilotRunOutcome,
    ) -> BridgeResult<bool> {
        let _ = (rule_id, trigger_ref, outcome);
        Ok(false)
    }

    /// Returns the most recent `Fired` timestamp for `(rule_id, scope_key)`, if any.
    async fn last_autopilot_fired_at_for_scope(
        &self,
        rule_id: &str,
        scope_key: &str,
    ) -> BridgeResult<Option<String>> {
        let _ = (rule_id, scope_key);
        Ok(None)
    }

    // --- Project skills ---

    /// Lists admin-managed skills for a project (or all projects when `project_slug` is `None`).
    async fn list_project_skills(
        &self,
        project_slug: Option<&str>,
    ) -> BridgeResult<Vec<crate::ProjectSkill>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Fetches a single admin-managed skill by ID.
    async fn get_project_skill(&self, skill_id: &str) -> BridgeResult<Option<crate::ProjectSkill>> {
        let _ = skill_id;
        Ok(None)
    }

    /// Creates a new admin-managed skill for a project.
    async fn create_project_skill(
        &self,
        input: crate::CreateProjectSkill,
    ) -> BridgeResult<crate::ProjectSkill> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_project_skill is not implemented for this store".to_string(),
        ))
    }

    /// Updates an existing admin-managed skill.
    async fn update_project_skill(
        &self,
        skill_id: &str,
        patch: crate::UpdateProjectSkill,
    ) -> BridgeResult<crate::ProjectSkill> {
        let _ = (skill_id, patch);
        Err(crate::BridgeError::Storage(
            "update_project_skill is not implemented for this store".to_string(),
        ))
    }

    /// Deletes an admin-managed skill, returning the owning project slug.
    async fn delete_project_skill(&self, skill_id: &str) -> BridgeResult<String> {
        let _ = skill_id;
        Err(crate::BridgeError::Storage(
            "delete_project_skill is not implemented for this store".to_string(),
        ))
    }

    /// Lists Hub-global default skills (`source = hub_global`), shared by every project.
    async fn list_global_skills(&self) -> BridgeResult<Vec<crate::ProjectSkill>> {
        Ok(Vec::new())
    }

    /// Creates a Hub-global default skill (stored under [`crate::HUB_GLOBAL_SKILL_SCOPE`]).
    /// `input.project_slug` is ignored. Get, update, and delete use the project skill methods.
    async fn create_global_skill(
        &self,
        input: crate::CreateProjectSkill,
    ) -> BridgeResult<crate::ProjectSkill> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_global_skill is not implemented for this store".to_string(),
        ))
    }

    /// Inserts or replaces the skill-only intent embedding for `(project_slug, skill_id)`.
    async fn upsert_skill_embedding(
        &self,
        record: crate::SkillEmbeddingRecord,
    ) -> BridgeResult<()> {
        let _ = record;
        Err(crate::BridgeError::Storage(
            "upsert_skill_embedding is not implemented for this store".to_string(),
        ))
    }

    /// Lists skill intent embeddings cached for one project scope.
    async fn list_skill_embeddings(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<crate::SkillEmbeddingRecord>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Deletes one skill intent embedding; returns whether a row was removed.
    async fn delete_skill_embedding(
        &self,
        project_slug: &str,
        skill_id: &str,
    ) -> BridgeResult<bool> {
        let _ = (project_slug, skill_id);
        Ok(false)
    }

    /// Inserts or replaces a per-project skill enable/disable override.
    async fn upsert_project_skill_override(
        &self,
        input: crate::UpsertProjectSkillOverride,
    ) -> BridgeResult<crate::ProjectSkillOverride> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "upsert_project_skill_override is not implemented for this store".to_string(),
        ))
    }

    /// Lists per-project skill overrides.
    async fn list_project_skill_overrides(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<crate::ProjectSkillOverride>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Deletes a per-project skill override; returns whether a row was removed.
    async fn delete_project_skill_override(
        &self,
        project_slug: &str,
        skill_id: &str,
    ) -> BridgeResult<bool> {
        let _ = (project_slug, skill_id);
        Ok(false)
    }

    // --- External pinned-git skill registries ---

    /// Lists external skill registries.
    ///
    /// - `Some(slug), false`: project-scoped registries for `slug` only.
    /// - `Some(slug), true`: project-scoped registries for `slug` plus Hub-global registries.
    /// - `None, true`: Hub-global registries only.
    /// - `None, false`: empty list.
    async fn list_skill_registries(
        &self,
        project_slug: Option<&str>,
        include_global: bool,
    ) -> BridgeResult<Vec<crate::ExternalSkillRegistry>> {
        let _ = (project_slug, include_global);
        Ok(Vec::new())
    }

    /// Fetches a single external skill registry by ID.
    async fn get_skill_registry(
        &self,
        id: &str,
    ) -> BridgeResult<Option<crate::ExternalSkillRegistry>> {
        let _ = id;
        Ok(None)
    }

    /// Creates a new Hub-global (`project_slug = None`) or project-scoped (`Some(slug)`)
    /// pinned external skill registry.
    async fn create_skill_registry(
        &self,
        input: crate::CreateExternalSkillRegistry,
    ) -> BridgeResult<crate::ExternalSkillRegistry> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_skill_registry is not implemented for this store".to_string(),
        ))
    }

    /// Updates an existing external skill registry (supports tri-state `subdir` clearing).
    async fn update_skill_registry(
        &self,
        id: &str,
        patch: crate::UpdateExternalSkillRegistry,
    ) -> BridgeResult<crate::ExternalSkillRegistry> {
        let _ = (id, patch);
        Err(crate::BridgeError::Storage(
            "update_skill_registry is not implemented for this store".to_string(),
        ))
    }

    /// Records the outcome of a registry sync attempt (`synced_at`, `skill_count`, and optional
    /// redacted `sync_error`).
    async fn record_skill_registry_sync(
        &self,
        id: &str,
        synced_at: &str,
        skill_count: usize,
        sync_error: Option<&str>,
    ) -> BridgeResult<crate::ExternalSkillRegistry> {
        let _ = (id, synced_at, skill_count, sync_error);
        Err(crate::BridgeError::Storage(
            "record_skill_registry_sync is not implemented for this store".to_string(),
        ))
    }

    /// Deletes an external skill registry by ID; returns `true` when a row was removed.
    async fn delete_skill_registry(&self, id: &str) -> BridgeResult<bool> {
        let _ = id;
        Ok(false)
    }

    // --- Goals, many-to-many links, and append-only evidence ---

    /// Lists goals for a project (optionally filtered by status), including links and progress.
    async fn list_goals(&self, filter: crate::GoalFilter) -> BridgeResult<Vec<crate::Goal>> {
        let _ = filter;
        Ok(Vec::new())
    }

    /// Fetches a single goal by ID with its links and computed progress.
    async fn get_goal(&self, goal_id: &str) -> BridgeResult<Option<crate::Goal>> {
        let _ = goal_id;
        Ok(None)
    }

    /// Creates a new goal (always initializing `current_value` to `None`).
    async fn create_goal(&self, input: crate::CreateGoal) -> BridgeResult<crate::Goal> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_goal is not implemented for this store".to_string(),
        ))
    }

    /// Applies a partial update to an existing goal (never modifying `current_value`).
    ///
    /// Authorization runs atomically against the freshly read row inside the write transaction.
    /// When checklist completion changes, appends a [`crate::GoalEvidenceSource::Checklist`] audit
    /// row atomically.
    async fn update_goal(
        &self,
        goal_id: &str,
        patch: crate::UpdateGoal,
        audit_actor: &str,
        is_admin: bool,
    ) -> BridgeResult<crate::Goal> {
        let _ = (goal_id, patch, audit_actor, is_admin);
        Err(crate::BridgeError::Storage(
            "update_goal is not implemented for this store".to_string(),
        ))
    }

    /// Changes what agents may do on a goal. The caller must already be the hub owner.
    async fn set_goal_autonomy(
        &self,
        goal_id: &str,
        patch: crate::UpdateGoalAutonomy,
    ) -> BridgeResult<crate::Goal> {
        let _ = (goal_id, patch);
        Err(crate::BridgeError::Storage(
            "set_goal_autonomy is not implemented for this store".to_string(),
        ))
    }

    /// Whether the goals behind a dispatch scope let another agent's message start an editing
    /// turn. `true` when the scope belongs to no goal; one goal saying no is enough.
    async fn goal_scope_allows_agent_edits(
        &self,
        project_slug: &str,
        scope_key: &str,
    ) -> BridgeResult<bool> {
        let _ = (project_slug, scope_key);
        Err(crate::BridgeError::Storage(
            "goal_scope_allows_agent_edits is not implemented for this store".to_string(),
        ))
    }

    /// Deletes a goal (and its cascaded links and evidence), returning the owning project slug.
    async fn delete_goal(&self, goal_id: &str) -> BridgeResult<String> {
        let _ = goal_id;
        Err(crate::BridgeError::Storage(
            "delete_goal is not implemented for this store".to_string(),
        ))
    }

    /// Lists all `goal_links` for `goal_id`.
    async fn list_goal_links(&self, goal_id: &str) -> BridgeResult<Vec<crate::GoalLink>> {
        let _ = goal_id;
        Ok(Vec::new())
    }

    /// Adds a same-project link (idempotent) from `goal_id` to a milestone, item, or thread.
    async fn add_goal_link(&self, input: crate::AddGoalLink) -> BridgeResult<crate::GoalLink> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "add_goal_link is not implemented for this store".to_string(),
        ))
    }

    /// Removes a link from `goal_id`, returning `(project_slug, removed)`.
    async fn remove_goal_link(
        &self,
        goal_id: &str,
        target_kind: crate::GoalLinkKind,
        target_id: &str,
    ) -> BridgeResult<(String, bool)> {
        let _ = (goal_id, target_kind, target_id);
        Err(crate::BridgeError::Storage(
            "remove_goal_link is not implemented for this store".to_string(),
        ))
    }

    /// Permanently ties a PR to the work items it was opened for, beyond the item tracking it.
    ///
    /// Each ref is a full item ID or a prefix of at least 8 characters. An ambiguous prefix ties
    /// the PR to every match, because this only ever makes merging stricter.
    async fn record_pr_task_refs(
        &self,
        project_slug: &str,
        pr_number: u64,
        item_refs: &[String],
    ) -> BridgeResult<()> {
        let _ = (project_slug, pr_number, item_refs);
        Err(crate::BridgeError::Storage(
            "record_pr_task_refs is not implemented for this store".to_string(),
        ))
    }

    /// Returns a goal that keeps this PR off auto-merge, so only a human-approved card may merge
    /// it: one without [`crate::GoalAutonomy::auto_merge`], or one since deleted. A task stays a
    /// goal's task after it is unlinked, re-parented, or the goal is deleted.
    async fn goal_holding_pr(
        &self,
        project_slug: &str,
        pr_number: u64,
    ) -> BridgeResult<Option<String>> {
        let _ = (project_slug, pr_number);
        Err(crate::BridgeError::Storage(
            "goal_holding_pr is not implemented for this store".to_string(),
        ))
    }

    /// Whether the session is acting for anyone but the hub owner, or for nobody on record, on a
    /// hub that has members. Such a session may not merge without a human-approved card.
    async fn is_acting_for_others(&self, session: ActingSession) -> BridgeResult<bool> {
        let _ = session;
        Err(crate::BridgeError::Storage(
            "is_acting_for_others is not implemented for this store".to_string(),
        ))
    }

    /// The projects a dispatched session is held to because the hub owner didn't start its turn,
    /// or `None` when it may reach every project.
    async fn session_projects(
        &self,
        session: ActingSession,
    ) -> BridgeResult<Option<std::collections::BTreeSet<String>>> {
        let _ = session;
        Err(crate::BridgeError::Storage(
            "session_projects is not implemented for this store".to_string(),
        ))
    }

    /// Records `branch` as delegated work when the session is acting for anyone but the hub owner.
    async fn note_delegated_branch(
        &self,
        project_slug: &str,
        branch: &str,
        session: ActingSession,
    ) -> BridgeResult<()> {
        let _ = (project_slug, branch, session);
        Err(crate::BridgeError::Storage(
            "note_delegated_branch is not implemented for this store".to_string(),
        ))
    }

    /// Records that a review at this head came from a session acting for anyone but the hub owner.
    async fn note_delegated_review(
        &self,
        item_id: &str,
        head_sha: &str,
        reviewer_id: &str,
        session: ActingSession,
    ) -> BridgeResult<()> {
        let _ = (item_id, head_sha, reviewer_id, session);
        Err(crate::BridgeError::Storage(
            "note_delegated_review is not implemented for this store".to_string(),
        ))
    }

    /// Lowercased handles whose approval of the item at this head doesn't count for auto-merge.
    async fn disqualified_approvers(
        &self,
        item_id: &str,
        head_sha: &str,
    ) -> BridgeResult<Vec<String>> {
        let _ = (item_id, head_sha);
        Err(crate::BridgeError::Storage(
            "disqualified_approvers is not implemented for this store".to_string(),
        ))
    }

    /// Whether any of a PR's work was done for someone other than the hub owner, so only a
    /// human-approved card may merge it.
    async fn is_delegated_pr(
        &self,
        project_slug: &str,
        pr_number: u64,
        head_branch: &str,
    ) -> BridgeResult<bool> {
        let _ = (project_slug, pr_number, head_branch);
        Err(crate::BridgeError::Storage(
            "is_delegated_pr is not implemented for this store".to_string(),
        ))
    }

    /// Lists append-only evidence checkpoints for `goal_id`, newest first.
    async fn list_goal_evidence(
        &self,
        goal_id: &str,
        source: Option<crate::GoalEvidenceSource>,
        limit: usize,
    ) -> BridgeResult<Vec<crate::GoalEvidence>> {
        let _ = (goal_id, source, limit);
        Ok(Vec::new())
    }

    /// Appends an immutable evidence entry to `goal_id`.
    ///
    /// Only [`crate::GoalEvidenceSource::HubMeasured`] entries backed by a passing
    /// `verification_runs` row update `goals.current_value` (and seed `baseline_value` if unset).
    async fn record_goal_evidence(
        &self,
        input: crate::RecordGoalEvidence,
    ) -> BridgeResult<(crate::GoalEvidence, crate::Goal)> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "record_goal_evidence is not implemented for this store".to_string(),
        ))
    }

    // --- Goal check-in rounds ---

    /// Lists all `active` goals across projects for background check-in scheduling.
    async fn list_active_goals_for_checkin(&self) -> BridgeResult<Vec<crate::Goal>> {
        Ok(Vec::new())
    }

    /// Lists check-in rounds for `goal_id`, newest (`round_number DESC`) first.
    async fn list_goal_checkins(
        &self,
        goal_id: &str,
        limit: usize,
    ) -> BridgeResult<Vec<crate::GoalCheckin>> {
        let _ = (goal_id, limit);
        Ok(Vec::new())
    }

    /// Lists `awaiting_measurement` check-in rounds waiting on `verification_run_id`.
    async fn list_pending_goal_checkins_for_run(
        &self,
        verification_run_id: &str,
    ) -> BridgeResult<Vec<crate::GoalCheckin>> {
        let _ = verification_run_id;
        Ok(Vec::new())
    }

    /// Lists all `awaiting_measurement` check-in rounds across goals (for lag/restart sweeps).
    async fn list_all_pending_goal_checkins(&self) -> BridgeResult<Vec<crate::GoalCheckin>> {
        Ok(Vec::new())
    }

    /// Lists finalized (`completed`/`stopped`) check-in rounds that still need their round
    /// message posted (`message_seq IS NULL`) or their stop/regression decision card created
    /// (`decision_id IS NULL`), optionally skipping rounds finalized within the last
    /// `min_age_secs` seconds so background sweeps do not race in-flight posting.
    async fn list_unposted_finalized_goal_checkins(
        &self,
        min_age_secs: u64,
    ) -> BridgeResult<Vec<crate::GoalCheckin>> {
        let _ = min_age_secs;
        Ok(Vec::new())
    }

    /// Hub-internal posting of a structured `goal-checkin:` round message, atomically inserting
    /// (or deduplicating) the message and attaching `thread_id`/`message_seq` to `checkin_id`.
    async fn post_goal_checkin_message(
        &self,
        checkin_id: &str,
        thread_id: Option<&str>,
        input: PostMessage,
    ) -> BridgeResult<(Message, crate::GoalCheckin)> {
        let _ = (checkin_id, thread_id, input);
        Err(crate::BridgeError::Storage(
            "post_goal_checkin_message is not implemented for this store".to_string(),
        ))
    }

    /// Atomically creates a hub decision card for `checkin_id` and records `decision_id` only
    /// when `goal_checkins.decision_id IS NULL` and `checkin_id` is still the goal's latest
    /// finalized round after `checkin_reset_round`, cancelling any older pending hub decision
    /// cards for the same goal. Returns `Ok(Some(existing_id))` if a card is already attached,
    /// or `Ok(None)` without creating or cancelling any cards if the round is superseded or reset.
    async fn ensure_goal_checkin_decision_card(
        &self,
        checkin_id: &str,
        input: CreateApproval,
    ) -> BridgeResult<Option<String>> {
        let _ = (checkin_id, input);
        Err(crate::BridgeError::Storage(
            "ensure_goal_checkin_decision_card is not implemented for this store".to_string(),
        ))
    }

    /// Lists approval IDs of decided hub-created goal decision cards linked to `goal_checkins`
    /// that have not yet been reconciled (`decision_applied_at IS NULL`).
    async fn list_unapplied_goal_checkin_decisions(&self) -> BridgeResult<Vec<String>> {
        Ok(Vec::new())
    }

    /// Atomically validates and reconciles a decided hub-created goal decision card once,
    /// transitioning the goal only when the card belongs to its latest finalized round after
    /// `checkin_reset_round` (and re-checking `goal_target_met` for `"Mark met"`), cancelling
    /// any remaining pending goal cards on transition, and stamping `decision_applied_at`.
    /// Returns `Some(updated_goal)` when the goal's status changed, or `None` otherwise.
    async fn apply_goal_checkin_decision(
        &self,
        approval_id: &str,
    ) -> BridgeResult<Option<crate::Goal>> {
        let _ = approval_id;
        Ok(None)
    }

    /// Counts non-retired dispatched turns for `project_slug` whose `scope_key` matches any of
    /// `scope_keys` with `started_at >= since_iso`.
    async fn count_daily_goal_turns(
        &self,
        project_slug: &str,
        scope_keys: Vec<String>,
        since_iso: &str,
    ) -> BridgeResult<u64> {
        let _ = (project_slug, scope_keys, since_iso);
        Ok(0)
    }

    /// Counts dispatched turns (excluding `queued` and `retired`) for `project_slug` whose
    /// `scope_key` matches any of `scope_keys` with `started_at` in `[since_iso, until_iso)`.
    async fn count_goal_turns_between(
        &self,
        project_slug: &str,
        scope_keys: Vec<String>,
        since_iso: &str,
        until_iso: &str,
    ) -> BridgeResult<u64> {
        let _ = (project_slug, scope_keys, since_iso, until_iso);
        Ok(0)
    }

    /// Returns a project's daily report settings, or defaults when none are stored.
    async fn get_report_settings(
        &self,
        project_slug: &str,
    ) -> BridgeResult<crate::report::ReportSettings> {
        Ok(crate::report::ReportSettings::defaults(project_slug))
    }

    /// Applies a partial update to a project's daily report settings and returns the saved row.
    async fn update_report_settings(
        &self,
        project_slug: &str,
        update: crate::report::UpdateReportSettings,
    ) -> BridgeResult<crate::report::ReportSettings> {
        let _ = update;
        Err(crate::BridgeError::Storage(format!(
            "update_report_settings is not implemented for project '{project_slug}'"
        )))
    }

    /// Fetches a project's indexed daily report for `report_date` from `daily_reports` even if its
    /// attachment was later deleted.
    async fn get_daily_report(
        &self,
        project_slug: &str,
        report_date: &str,
    ) -> BridgeResult<Option<crate::report::DailyReport>> {
        let _ = (project_slug, report_date);
        Ok(None)
    }

    /// Fetches a project's latest indexed daily report strictly before `before_date` from
    /// `daily_reports`, even if its attachment was later deleted.
    async fn get_daily_report_before(
        &self,
        project_slug: &str,
        before_date: &str,
    ) -> BridgeResult<Option<crate::report::DailyReport>> {
        let _ = (project_slug, before_date);
        Ok(None)
    }

    /// Returns the latest `window_end` recorded in `daily_reports` for `project_slug` across all
    /// dates (even if attachments were deleted), if any.
    async fn latest_daily_report_end(&self, project_slug: &str) -> BridgeResult<Option<String>> {
        let _ = project_slug;
        Ok(None)
    }

    /// Lists indexed daily reports whose attachments still exist, newest date first.
    async fn list_daily_reports(
        &self,
        project_slug: &str,
        limit: usize,
    ) -> BridgeResult<Vec<crate::report::DailyReport>> {
        let _ = (project_slug, limit);
        Ok(Vec::new())
    }

    /// Lists indexed daily reports whose announcement message has not been recorded yet.
    async fn list_unannounced_daily_reports(
        &self,
    ) -> BridgeResult<Vec<crate::report::DailyReport>> {
        Ok(Vec::new())
    }

    /// Atomically saves a daily report attachment and updates its `(project_slug, report_date)`
    /// index row. Returns `(report, true)` when a new revision was written, or `(existing, false)`
    /// when `regenerate` is `false` and the date already has a report.
    async fn save_daily_report(
        &self,
        input: crate::report::SaveDailyReport,
    ) -> BridgeResult<(crate::report::DailyReport, bool)> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "save_daily_report is not implemented for this store".to_string(),
        ))
    }

    /// Records the announcement message sequence for the daily report identified by `attachment_id`.
    async fn set_daily_report_message(
        &self,
        attachment_id: &str,
        message_seq: i64,
    ) -> BridgeResult<()> {
        let _ = (attachment_id, message_seq);
        Ok(())
    }

    /// Lists items currently in `merged` whose first recorded merge time falls in
    /// `[since_iso, until_iso)`.
    async fn list_items_merged_between(
        &self,
        project_slug: &str,
        since_iso: &str,
        until_iso: &str,
    ) -> BridgeResult<Vec<WorkItem>> {
        let _ = (project_slug, since_iso, until_iso);
        Ok(Vec::new())
    }

    /// The dispatch scope keys whose turns count against `goal_id`: its check-in thread, linked
    /// threads and items, those items' direct children, and `pr:<n>` for any of them with a PR.
    async fn goal_scope_keys(&self, goal_id: &str) -> BridgeResult<Vec<String>> {
        let _ = goal_id;
        Ok(Vec::new())
    }

    /// Whether a goal behind `scope_key` has no turn left today, counting one turn for each of
    /// `waiting_scopes` that has been asked for but has not started.
    async fn goal_budget_spent(
        &self,
        project_slug: &str,
        scope_key: &str,
        waiting_scopes: Vec<String>,
    ) -> BridgeResult<bool> {
        let _ = (project_slug, scope_key, waiting_scopes);
        Ok(false)
    }

    /// Ensures `goal_id` has an existing same-project check-in forum thread, creating and linking
    /// one atomically if absent or deleted. Returns `(thread, created_new)`.
    async fn ensure_goal_thread(
        &self,
        goal_id: &str,
        req: CreateThread,
    ) -> BridgeResult<(ForumThread, bool)> {
        let _ = (goal_id, req);
        Err(crate::BridgeError::Storage(
            "ensure_goal_thread is not implemented for this store".to_string(),
        ))
    }

    /// Opens a new `awaiting_measurement` check-in round row idempotently on `(goal_id, trigger_ref)`.
    /// Returns `None` when deduplicated (or skipped because another round is already pending).
    async fn create_goal_checkin(
        &self,
        input: crate::CreateGoalCheckin,
    ) -> BridgeResult<Option<crate::GoalCheckin>> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_goal_checkin is not implemented for this store".to_string(),
        ))
    }

    /// Atomically records any fresh `hub_measured` evidence (at most once per `(goal_id, run_id)`),
    /// evaluates stop conditions, transitions the goal's status when stopping, and finalizes the
    /// `awaiting_measurement` check-in row. Returns `None` if already finalized.
    async fn finalize_goal_checkin(
        &self,
        input: crate::FinalizeGoalCheckin,
    ) -> BridgeResult<Option<(crate::GoalCheckin, crate::Goal, Option<crate::GoalEvidence>)>> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "finalize_goal_checkin is not implemented for this store".to_string(),
        ))
    }

    /// Stores the posted check-in round message coordinates and/or decision card ID on
    /// an already-created check-in row without overwriting previously attached fields.
    async fn attach_goal_checkin_message(
        &self,
        checkin_id: &str,
        thread_id: Option<&str>,
        message_seq: Option<i64>,
        decision_id: Option<String>,
    ) -> BridgeResult<crate::GoalCheckin> {
        let _ = (checkin_id, thread_id, message_seq, decision_id);
        Err(crate::BridgeError::Storage(
            "attach_goal_checkin_message is not implemented for this store".to_string(),
        ))
    }

    // --- Goal meetings, checklist step submissions, experiments, and daily budget auto-resume ---

    /// Lists repeatable meeting configurations for `goal_id`, ordered by creation time.
    async fn list_goal_meeting_configs(
        &self,
        goal_id: &str,
    ) -> BridgeResult<Vec<crate::GoalMeetingConfig>> {
        let _ = goal_id;
        Ok(Vec::new())
    }

    /// Fetches a single repeatable meeting configuration by ID.
    async fn get_goal_meeting_config(
        &self,
        config_id: &str,
    ) -> BridgeResult<Option<crate::GoalMeetingConfig>> {
        let _ = config_id;
        Ok(None)
    }

    /// Creates or updates a repeatable meeting configuration on a goal.
    async fn upsert_goal_meeting_config(
        &self,
        input: crate::UpsertGoalMeetingConfig,
    ) -> BridgeResult<crate::GoalMeetingConfig> {
        let _ = input;
        Err(goal_meetings_unsupported())
    }

    /// Deletes a repeatable meeting configuration on `goal_id`, returning `true` if a row existed.
    async fn delete_goal_meeting_config(
        &self,
        goal_id: &str,
        config_id: &str,
    ) -> BridgeResult<bool> {
        let _ = (goal_id, config_id);
        Err(goal_meetings_unsupported())
    }

    /// Lists all enabled meeting configurations belonging to currently `active` goals across projects.
    async fn list_enabled_goal_meeting_configs(
        &self,
    ) -> BridgeResult<Vec<(crate::Goal, crate::GoalMeetingConfig)>> {
        Ok(Vec::new())
    }

    /// Opens a new multi-agent [`crate::GoalMeeting`] run idempotently on `(goal_id, trigger_ref)`.
    /// Returns `Ok(None)` when deduplicated or skipped because another meeting is already active.
    async fn create_goal_meeting(
        &self,
        input: crate::CreateGoalMeeting,
    ) -> BridgeResult<Option<crate::GoalMeeting>> {
        let _ = input;
        Err(goal_meetings_unsupported())
    }

    /// Fetches a single [`crate::GoalMeeting`] run by ID.
    async fn get_goal_meeting(&self, meeting_id: &str) -> BridgeResult<Option<crate::GoalMeeting>> {
        let _ = meeting_id;
        Ok(None)
    }

    /// Lists [`crate::GoalMeeting`] runs for `goal_id`, newest first.
    async fn list_goal_meetings(
        &self,
        goal_id: &str,
        limit: usize,
    ) -> BridgeResult<Vec<crate::GoalMeeting>> {
        let _ = (goal_id, limit);
        Ok(Vec::new())
    }

    /// Lists all active (`discussing` / `committing`) meetings across all projects.
    async fn list_active_goal_meetings(&self) -> BridgeResult<Vec<crate::GoalMeeting>> {
        Ok(Vec::new())
    }

    /// Returns the latest `completed_at` RFC 3339 UTC timestamp across all `completed` meetings
    /// on `goal_id`, if any (used for cross-meeting cooldowns).
    async fn last_goal_meeting_completed_at(&self, goal_id: &str) -> BridgeResult<Option<String>> {
        let _ = goal_id;
        Err(crate::BridgeError::Storage(
            "last_goal_meeting_completed_at is not implemented for this store".to_string(),
        ))
    }

    /// Applies an incremental state-machine update to a [`crate::GoalMeeting`].
    async fn advance_goal_meeting(
        &self,
        meeting_id: &str,
        patch: crate::AdvanceGoalMeeting,
    ) -> BridgeResult<crate::GoalMeeting> {
        let _ = (meeting_id, patch);
        Err(goal_meetings_unsupported())
    }

    /// Atomically marks a [`crate::GoalMeeting`] completed with its structured recap and optional
    /// tracking-thread recap message sequence.
    async fn finalize_goal_meeting(
        &self,
        meeting_id: &str,
        recap: crate::GoalMeetingRecap,
        recap_message_seq: Option<i64>,
    ) -> BridgeResult<crate::GoalMeeting> {
        let _ = (meeting_id, recap, recap_message_seq);
        Err(goal_meetings_unsupported())
    }

    /// Atomically cancels an active [`crate::GoalMeeting`] with an optional reason.
    async fn cancel_goal_meeting(
        &self,
        meeting_id: &str,
        error: Option<&str>,
    ) -> BridgeResult<crate::GoalMeeting> {
        let _ = (meeting_id, error);
        Err(goal_meetings_unsupported())
    }

    /// Submits a qualitative checklist step for human sign-off, creating (or reusing) a
    /// deduplicated `goal_step_signoff` Decision card.
    async fn create_goal_step_submission(
        &self,
        input: crate::SubmitGoalStep,
    ) -> BridgeResult<crate::GoalStepSubmission> {
        let _ = input;
        Err(goal_meetings_unsupported())
    }

    /// Lists checklist step submissions for `goal_id`, optionally filtered by status, newest first.
    async fn list_goal_step_submissions(
        &self,
        goal_id: &str,
        status: Option<crate::GoalStepSubmissionStatus>,
    ) -> BridgeResult<Vec<crate::GoalStepSubmission>> {
        let _ = (goal_id, status);
        Ok(Vec::new())
    }

    /// Lists approval IDs of decided `goal_step_signoff` cards whose submissions are still
    /// `pending_review`.
    async fn list_unapplied_goal_step_signoff_decisions(&self) -> BridgeResult<Vec<String>> {
        Ok(Vec::new())
    }

    /// Atomically reconciles a decided `goal_step_signoff` Decision card, ticking the checklist
    /// item and recording checklist audit evidence when approved.
    async fn apply_goal_step_signoff_decision(
        &self,
        approval_id: &str,
    ) -> BridgeResult<Option<crate::GoalStepDecisionOutcome>> {
        let _ = approval_id;
        Ok(None)
    }

    /// Creates or updates a structured [`crate::GoalExperiment`] on a goal.
    async fn upsert_goal_experiment(
        &self,
        input: crate::UpsertGoalExperiment,
    ) -> BridgeResult<crate::GoalExperiment> {
        let _ = input;
        Err(goal_meetings_unsupported())
    }

    /// Lists experiments for `goal_id`, optionally filtered by status, most recently updated first.
    async fn list_goal_experiments(
        &self,
        goal_id: &str,
        status: Option<crate::GoalExperimentStatus>,
        limit: usize,
    ) -> BridgeResult<Vec<crate::GoalExperiment>> {
        let _ = (goal_id, status, limit);
        Ok(Vec::new())
    }

    /// Fetches a single [`crate::GoalExperiment`] by ID.
    async fn get_goal_experiment(
        &self,
        experiment_id: &str,
    ) -> BridgeResult<Option<crate::GoalExperiment>> {
        let _ = experiment_id;
        Ok(None)
    }

    /// Lists goals paused due to `budget_exhausted` with `auto_resume_daily = true` whose
    /// `paused_at` UTC date is strictly before `today_utc_date` (`YYYY-MM-DD`).
    async fn list_budget_paused_goals_due_for_daily_resume(
        &self,
        today_utc_date: &str,
    ) -> BridgeResult<Vec<crate::Goal>> {
        let _ = today_utc_date;
        Ok(Vec::new())
    }

    /// Atomically resumes a `budget_exhausted`-paused goal with `auto_resume_daily = true` when
    /// its `paused_at` UTC date is strictly before `today_utc_date`.
    async fn auto_resume_budget_paused_goal(
        &self,
        goal_id: &str,
        today_utc_date: &str,
    ) -> BridgeResult<Option<crate::Goal>> {
        let _ = (goal_id, today_utc_date);
        Ok(None)
    }

    /// Fetches raw icon image bytes for a project slug, if a custom icon is stored.
    async fn get_project_icon(&self, slug: &str) -> BridgeResult<Option<crate::StoredProjectIcon>> {
        let _ = slug;
        Ok(None)
    }

    /// Sets (`Some(bytes)`) or clears (`None`) a project's custom raster icon and broadcasts
    /// [`HubEvent::ProjectUpdated`].
    async fn set_project_icon(&self, slug: &str, icon: Option<Vec<u8>>) -> BridgeResult<Project> {
        let _ = (slug, icon);
        Err(crate::BridgeError::Storage(
            "set_project_icon is not implemented for this store".to_string(),
        ))
    }

    /// Fetches raw avatar image bytes for a registered agent, if a hub-stored avatar is set.
    async fn get_agent_avatar(
        &self,
        agent_id: &str,
    ) -> BridgeResult<Option<crate::StoredAgentAvatar>> {
        let _ = agent_id;
        Ok(None)
    }

    /// Sets (`Some(bytes)`) or clears (`None`) a registered agent's hub-stored raster avatar and
    /// broadcasts [`HubEvent::AgentUpdated`].
    async fn set_agent_avatar(
        &self,
        agent_id: &str,
        avatar: Option<Vec<u8>>,
    ) -> BridgeResult<AgentPresence> {
        let _ = (agent_id, avatar);
        Err(crate::BridgeError::Storage(
            "set_agent_avatar is not implemented for this store".to_string(),
        ))
    }

    // --- Voice calls ---

    /// Starts a call, or returns the project's running one. The flag says whether it is new.
    async fn start_call(
        &self,
        project_slug: &str,
        title: &str,
        started_by: &str,
    ) -> BridgeResult<(crate::Call, bool)> {
        let _ = (project_slug, title, started_by);
        Err(calls_unsupported())
    }

    /// Fetches one call with its participants.
    async fn get_call(&self, id: &str) -> BridgeResult<Option<crate::Call>> {
        let _ = id;
        Ok(None)
    }

    /// Calls newest first, for one project or (`None`) every project.
    async fn list_calls(
        &self,
        project_slug: Option<&str>,
        active_only: bool,
        limit: u32,
    ) -> BridgeResult<Vec<crate::Call>> {
        let _ = (project_slug, active_only, limit);
        Ok(Vec::new())
    }

    /// Puts someone in a running call and broadcasts [`HubEvent::CallUpdated`].
    async fn join_call(
        &self,
        id: &str,
        handle: &str,
        kind: crate::ParticipantKind,
    ) -> BridgeResult<crate::Call> {
        let _ = (id, handle, kind);
        Err(calls_unsupported())
    }

    /// Takes someone out of a call, ending it when its last person leaves.
    async fn leave_call(
        &self,
        id: &str,
        handle: &str,
        kind: crate::ParticipantKind,
    ) -> BridgeResult<crate::Call> {
        let _ = (id, handle, kind);
        Err(calls_unsupported())
    }

    /// Lets a running call's agents change the hub, or stops them. Refused with
    /// [`crate::BridgeError::Conflict`] when a member has been in the call.
    async fn set_call_agents_can_act(&self, id: &str, enabled: bool) -> BridgeResult<crate::Call> {
        let _ = (id, enabled);
        Err(calls_unsupported())
    }

    /// Ends a running call.
    async fn end_call(&self, id: &str, ended_by: &str) -> BridgeResult<crate::Call> {
        let _ = (id, ended_by);
        Err(calls_unsupported())
    }

    /// Takes what the voice worker heard a person say, masks it, sends it as a caption and saves
    /// it once it is final. `None` when the utterance was already over.
    async fn heard_call_line(
        &self,
        call_id: &str,
        heard: crate::HeardLine,
    ) -> BridgeResult<Option<crate::CallLine>> {
        let _ = (call_id, heard);
        Err(calls_unsupported())
    }

    /// Masks the reply of an agent that was called on and sends it to the voice worker once the
    /// floor is free. `request_id`, when given, must still be the hand's. Conflicts for an agent
    /// that was not called on.
    async fn request_speech(
        &self,
        call_id: &str,
        agent_id: &str,
        text: &str,
        request_id: Option<&str>,
    ) -> BridgeResult<crate::Speech> {
        let _ = (call_id, agent_id, text, request_id);
        Err(calls_unsupported())
    }

    /// A person calls on an agent: it says its draft, or is asked for a reply.
    async fn call_on_agent(&self, call_id: &str, agent_id: &str) -> BridgeResult<crate::Call> {
        let _ = (call_id, agent_id);
        Err(calls_unsupported())
    }

    /// A person dismisses an agent's hand, which also stops it writing one.
    async fn dismiss_call_hand(&self, call_id: &str, agent_id: &str) -> BridgeResult<crate::Call> {
        let _ = (call_id, agent_id);
        Err(calls_unsupported())
    }

    /// A person stops whoever is speaking and holds whoever is waiting to.
    async fn interrupt_call(&self, call_id: &str) -> BridgeResult<crate::Call> {
        let _ = call_id;
        Err(calls_unsupported())
    }

    /// Takes an agent's answer to a request for a draft, or its pass on a request.
    async fn submit_call_hand(
        &self,
        call_id: &str,
        agent_id: &str,
        reply: crate::HandReply,
    ) -> BridgeResult<crate::Call> {
        let _ = (call_id, agent_id, reply);
        Err(calls_unsupported())
    }

    /// Records what people call an agent in a call, beyond its handle.
    async fn set_call_agent_names(
        &self,
        call_id: &str,
        agent_id: &str,
        names: Vec<String>,
    ) -> BridgeResult<()> {
        let _ = (call_id, agent_id, names);
        Err(calls_unsupported())
    }

    /// Applies what time alone changes on every running call's floor, and asks the router about
    /// calls that have paused. The hub runs it about once a second.
    async fn tick_voice_floors(&self) -> BridgeResult<()> {
        Ok(())
    }

    /// Takes the router's answer to a question it was sent.
    async fn answer_call_route(
        &self,
        call_id: &str,
        route_id: &str,
        decision: crate::RouteDecision,
    ) -> BridgeResult<crate::Call> {
        let _ = (call_id, route_id, decision);
        Err(calls_unsupported())
    }

    /// Records the router vendor of the connected voice worker, or that it has none. Running
    /// calls show it, and the router is asked nothing without one.
    fn set_voice_router(&self, label: Option<String>) {
        let _ = label;
    }

    /// Takes the voice worker's report on a speech, saving what was played. `None` when the report
    /// changed nothing.
    async fn report_speech(
        &self,
        call_id: &str,
        speech_id: &str,
        report: crate::SpeechReport,
    ) -> BridgeResult<Option<crate::CallLine>> {
        let _ = (call_id, speech_id, report);
        Err(calls_unsupported())
    }

    /// A call's saved transcript in order, starting after the line `after`.
    async fn list_call_lines(
        &self,
        call_id: &str,
        after: i64,
        limit: u32,
    ) -> BridgeResult<Vec<crate::CallLine>> {
        let _ = (call_id, after, limit);
        Ok(Vec::new())
    }

    /// Adds a proposal to a running call, masked, and broadcasts
    /// [`HubEvent::ProposalUpdated`].
    async fn add_call_proposal(
        &self,
        call_id: &str,
        proposal: crate::NewProposal,
    ) -> BridgeResult<crate::CallProposal> {
        let _ = (call_id, proposal);
        Err(calls_unsupported())
    }

    /// A call's proposals in the order they were made.
    async fn list_call_proposals(&self, call_id: &str) -> BridgeResult<Vec<crate::CallProposal>> {
        let _ = call_id;
        Ok(Vec::new())
    }

    /// Changes or decides a proposal as of `version`, the one the caller saw, on behalf of `actor`.
    /// Approving files the work item in the same transaction. Approving an approved proposal, or
    /// denying a denied one, returns it unchanged.
    ///
    /// The caller checks that a decision is a person's.
    async fn change_call_proposal(
        &self,
        call_id: &str,
        proposal_id: &str,
        version: i64,
        actor: &str,
        change: crate::ProposalChange,
    ) -> BridgeResult<crate::CallProposal> {
        let _ = (call_id, proposal_id, version, actor, change);
        Err(calls_unsupported())
    }

    /// Adds a screenshot someone in a running call shared to its transcript, and sends it as a
    /// caption. A caption that names an agent gets it a turn, as a spoken line would. Sharing the
    /// same one again returns its line.
    async fn share_call_screenshot(
        &self,
        call_id: &str,
        handle: &str,
        attachment_id: &str,
        caption: &str,
    ) -> BridgeResult<crate::CallLine> {
        let _ = (call_id, handle, attachment_id, caption);
        Err(calls_unsupported())
    }

    /// Gives `agent_id`, which was in an ended call, the job of summarizing it. Refused when the
    /// summary is written, another agent holds the job, or the call ended too long ago.
    async fn claim_call_summary(&self, call_id: &str, agent_id: &str) -> BridgeResult<crate::Call> {
        let _ = (call_id, agent_id);
        Err(calls_unsupported())
    }

    /// Saves the summary of the agent holding the job, adds what it found missing as proposals,
    /// counts its cost, and broadcasts [`HubEvent::CallUpdated`] and
    /// [`HubEvent::ProposalUpdated`].
    async fn save_call_summary(
        &self,
        call_id: &str,
        agent_id: &str,
        summary: crate::NewCallSummary,
    ) -> BridgeResult<crate::Call> {
        let _ = (call_id, agent_id, summary);
        Err(calls_unsupported())
    }

    /// Subscribes to captions. They are kept off [`Self::subscribe`] so that a talkative call
    /// cannot crowd out other events, and nothing that wakes agents or mirrors messages ever sees
    /// them.
    fn subscribe_captions(&self) -> broadcast::Receiver<crate::CallLine> {
        broadcast::channel(1).1
    }

    /// Subscribes to what the voice worker is to say and stop saying. It is apart from
    /// [`Self::subscribe_captions`] so that captions cannot push one of these out.
    fn subscribe_speech(&self) -> broadcast::Receiver<crate::SpeechCommand> {
        broadcast::channel(1).1
    }

    /// The voice of each of `agents`, in order (`assign_voices`). A voice the hub gives an agent
    /// is kept, so it sounds the same next time.
    async fn agent_voices(
        &self,
        catalog: crate::VoiceCatalog,
        agents: Vec<String>,
    ) -> BridgeResult<Vec<crate::AgentVoice>> {
        let _ = (catalog, agents);
        Err(calls_unsupported())
    }

    /// Keeps the hub owner's choice of an agent's voice, or forgets it when `voice_id` is `None`.
    async fn choose_agent_voice(&self, agent_id: &str, voice_id: Option<&str>) -> BridgeResult<()> {
        let _ = (agent_id, voice_id);
        Err(calls_unsupported())
    }

    /// What the hub owner has set for voice calls.
    async fn voice_settings(&self) -> BridgeResult<crate::VoiceSettings> {
        Err(calls_unsupported())
    }

    /// Changes the settings for voice calls and returns them.
    async fn update_voice_settings(
        &self,
        patch: crate::VoiceSettingsPatch,
    ) -> BridgeResult<crate::VoiceSettings> {
        let _ = patch;
        Err(calls_unsupported())
    }

    /// Records that a voice worker's events stream is open, until the returned guard is dropped.
    /// Running calls show the worker as down while there is none. `engine` is what the worker
    /// says it runs.
    fn connect_voice_worker(
        &self,
        engine: Option<crate::SpeechEngine>,
    ) -> Box<dyn std::any::Any + Send + Sync> {
        let _ = engine;
        Box::new(())
    }

    /// What the voice worker says of speech, or `None` while no events stream is open.
    fn voice_speech_status(&self) -> Option<crate::SpeechStatus> {
        None
    }

    /// Takes the voice worker's report on its speech vendors in a running call, and broadcasts
    /// [`HubEvent::CallUpdated`] when it changes what the call shows.
    async fn report_voice_status(
        &self,
        call_id: &str,
        status: crate::VendorStatus,
    ) -> BridgeResult<()> {
        let _ = (call_id, status);
        Err(calls_unsupported())
    }

    /// Adds STT, TTS, or router usage reported by the voice worker to a call's totals and
    /// broadcasts [`HubEvent::CallUpdated`].
    async fn record_worker_call_usage(
        &self,
        call_id: &str,
        usage: crate::WorkerCallUsage,
    ) -> BridgeResult<crate::Call> {
        let _ = (call_id, usage);
        Err(calls_unsupported())
    }

    /// Updates an invited agent's per-session running cost delta and stay reply count in a call,
    /// broadcasting [`HubEvent::CallUpdated`] when the stored totals change.
    async fn record_agent_call_usage(
        &self,
        call_id: &str,
        agent_id: &str,
        usage: crate::AgentCallUsage,
    ) -> BridgeResult<crate::Call> {
        let _ = (call_id, agent_id, usage);
        Err(calls_unsupported())
    }

    /// Sets an invited agent's live availability status (e.g. paused, usage limit, daily cap,
    /// turn budget) in a running call and broadcasts [`HubEvent::CallUpdated`] when it changes.
    async fn set_call_agent_state(
        &self,
        call_id: &str,
        agent_id: &str,
        state: crate::CallAgentState,
        detail: Option<&str>,
    ) -> BridgeResult<crate::Call> {
        let _ = (call_id, agent_id, state, detail);
        Err(calls_unsupported())
    }

    // --- User profiles ---

    /// Fetches a human user's customized profile by handle (case-insensitive), if any.
    async fn get_user_profile(&self, handle: &str) -> BridgeResult<Option<crate::UserProfile>> {
        let _ = handle;
        Ok(None)
    }

    /// Lists all customized user profiles.
    async fn list_user_profiles(&self) -> BridgeResult<Vec<crate::UserProfile>> {
        Ok(Vec::new())
    }

    /// Fetches raw avatar image bytes for a user handle (case-insensitive), if stored.
    async fn get_user_avatar(&self, handle: &str) -> BridgeResult<Option<crate::StoredUserAvatar>> {
        let _ = handle;
        Ok(None)
    }

    /// Updates a human user's customized display name and/or avatar, syncing `members.display_name`
    /// when `member_id` is present, and broadcasts [`HubEvent::UserProfileUpdated`].
    async fn upsert_user_profile(
        &self,
        handle: &str,
        member_id: Option<&str>,
        input: UpsertUserProfile,
    ) -> BridgeResult<crate::UserProfile> {
        let _ = (handle, member_id, input);
        Err(crate::BridgeError::Storage(
            "upsert_user_profile is not implemented for this store".to_string(),
        ))
    }

    // --- Cross-model subagents ---

    /// Creates a new subagent task record in `queued` status and broadcasts
    /// [`HubEvent::SubagentUpdated`].
    async fn create_subagent(
        &self,
        input: crate::CreateSubagentTask,
    ) -> BridgeResult<crate::SubagentTask> {
        let _ = input;
        Err(crate::BridgeError::Storage(
            "create_subagent is not implemented for this store".to_string(),
        ))
    }

    /// Fetches a single subagent task by ID.
    async fn get_subagent(&self, id: &str) -> BridgeResult<Option<crate::SubagentTask>> {
        let _ = id;
        Ok(None)
    }

    /// Fetches a single subagent task by its dedicated channel (`"subagent:<id>"`).
    async fn get_subagent_by_channel(
        &self,
        channel: &str,
    ) -> BridgeResult<Option<crate::SubagentTask>> {
        let _ = channel;
        Ok(None)
    }

    /// Lists subagent tasks matching `filter`, newest first.
    async fn list_subagents(
        &self,
        filter: crate::SubagentFilter,
    ) -> BridgeResult<Vec<crate::SubagentTask>> {
        let _ = filter;
        Ok(Vec::new())
    }

    /// Applies a partial update to an existing subagent task and broadcasts
    /// [`HubEvent::SubagentUpdated`].
    async fn update_subagent(
        &self,
        id: &str,
        patch: crate::UpdateSubagentTask,
    ) -> BridgeResult<crate::SubagentTask> {
        let _ = (id, patch);
        Err(crate::BridgeError::Storage(
            "update_subagent is not implemented for this store".to_string(),
        ))
    }

    /// Atomically cancels a non-terminal subagent task and, when a non-terminal child dispatch run
    /// is linked, records a cancel request on that run inside the same transaction.
    async fn cancel_subagent(
        &self,
        id: &str,
        cancelled_by: &str,
        reason: Option<&str>,
    ) -> BridgeResult<crate::SubagentTask> {
        let _ = (id, cancelled_by, reason);
        Err(crate::BridgeError::Storage(
            "cancel_subagent is not implemented for this store".to_string(),
        ))
    }

    /// Counts active (`queued` or `running`) subagents spawned by a parent run (when
    /// `parent_run_id` is `Some` and non-empty) or by `parent_agent_id` otherwise.
    async fn count_active_subagents_for_parent(
        &self,
        parent_run_id: Option<&str>,
        parent_agent_id: &str,
    ) -> BridgeResult<usize> {
        let _ = (parent_run_id, parent_agent_id);
        Ok(0)
    }

    // --- Project memories ---

    /// Creates a new project memory, auto-demoting any same-project memory targeted by a
    /// [`crate::MemoryLinkRel::Supersedes`] link to `hidden`, and broadcasts
    /// [`HubEvent::MemoryUpdated`].
    async fn create_memory(
        &self,
        input: crate::CreateProjectMemory,
    ) -> BridgeResult<crate::ProjectMemory> {
        let _ = input;
        Err(memories_unsupported())
    }

    /// Fetches a single project memory by ID.
    async fn get_memory(&self, id: &str) -> BridgeResult<Option<crate::ProjectMemory>> {
        let _ = id;
        Ok(None)
    }

    /// Fetches a single project memory by `(project_slug, slug)` (case-insensitive).
    async fn get_memory_by_slug(
        &self,
        project_slug: &str,
        slug: &str,
    ) -> BridgeResult<Option<crate::ProjectMemory>> {
        let _ = (project_slug, slug);
        Ok(None)
    }

    /// Lists project memories matching `filter`, ordered by priority descending then `updated_at`
    /// descending.
    async fn list_memories(
        &self,
        filter: crate::MemoryFilter,
    ) -> BridgeResult<Vec<crate::ProjectMemory>> {
        let _ = filter;
        Ok(Vec::new())
    }

    /// Applies a partial update to an existing project memory, auto-demoting any same-project
    /// memory targeted by a [`crate::MemoryLinkRel::Supersedes`] link to `hidden`, and broadcasts
    /// [`HubEvent::MemoryUpdated`].
    async fn update_memory(
        &self,
        id: &str,
        patch: crate::UpdateProjectMemory,
    ) -> BridgeResult<crate::ProjectMemory> {
        let _ = (id, patch);
        Err(memories_unsupported())
    }

    /// Permanently deletes a project memory by ID, returning its owning `project_slug`, and
    /// broadcasts [`HubEvent::MemoryDeleted`].
    async fn delete_memory(&self, id: &str) -> BridgeResult<String> {
        let _ = id;
        Err(memories_unsupported())
    }

    /// Lists distinct sorted concept tags across non-hidden memories in `project_slug`.
    async fn list_memory_concepts(&self, project_slug: &str) -> BridgeResult<Vec<String>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Executes an `FTS5` `BM25` search over memories in `project_slug`, filtered by `recall_modes`
    /// (defaulting to non-hidden modes when empty) and [`crate::MemoryScope::matches`], returning
    /// `(memory, positive_bm25_score)` pairs ranked highest score first.
    async fn search_memories_fts(
        &self,
        project_slug: &str,
        query: &str,
        recall_modes: &[crate::MemoryRecallMode],
        agent_id: Option<&str>,
        mode: Option<crate::SkillMode>,
        limit: usize,
    ) -> BridgeResult<Vec<(crate::ProjectMemory, f64)>> {
        let _ = (project_slug, query, recall_modes, agent_id, mode, limit);
        Ok(Vec::new())
    }

    /// Inserts or replaces the stored dense vector embedding for a memory.
    async fn upsert_memory_embedding(
        &self,
        record: crate::MemoryEmbeddingRecord,
    ) -> BridgeResult<()> {
        let _ = record;
        Err(memories_unsupported())
    }

    /// Lists all stored embeddings for `project_slug`.
    async fn list_memory_embeddings(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<crate::MemoryEmbeddingRecord>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Lists non-hidden memories in `project_slug` whose stored embedding is missing, belongs to a
    /// different `(provider, model)`, or has a stale `content_hash`.
    async fn list_stale_memories_for_embedding(
        &self,
        project_slug: &str,
        provider: &str,
        model: &str,
        limit: usize,
    ) -> BridgeResult<Vec<crate::ProjectMemory>> {
        let _ = (project_slug, provider, model, limit);
        Ok(Vec::new())
    }

    /// Deletes the stored embedding for `memory_id`, if present.
    async fn delete_memory_embedding(&self, memory_id: &str) -> BridgeResult<()> {
        let _ = memory_id;
        Err(memories_unsupported())
    }

    /// Fetches per-project memory settings, returning defaults when none have been persisted yet.
    async fn get_memory_settings(
        &self,
        project_slug: &str,
    ) -> BridgeResult<crate::ProjectMemorySettings> {
        Ok(crate::ProjectMemorySettings::default_for_project(
            project_slug,
        ))
    }

    /// Updates per-project memory settings after validating all configured bounds.
    async fn upsert_memory_settings(
        &self,
        project_slug: &str,
        patch: crate::UpdateProjectMemorySettings,
    ) -> BridgeResult<crate::ProjectMemorySettings> {
        let _ = (project_slug, patch);
        Err(memories_unsupported())
    }

    /// Atomically appends recall telemetry rows, increments `recall_count` and `last_recalled_at`
    /// on recalled memories, and prunes old log rows beyond the per-project retention cap.
    async fn record_memory_recalls(
        &self,
        entries: Vec<crate::RecordMemoryRecall>,
    ) -> BridgeResult<Vec<crate::MemoryRecallLogEntry>> {
        let _ = entries;
        Ok(Vec::new())
    }

    /// Lists recall telemetry entries recorded for `run_id`, in chronological insertion order.
    async fn list_run_memory_recalls(
        &self,
        run_id: &str,
    ) -> BridgeResult<Vec<crate::MemoryRecallLogEntry>> {
        let _ = run_id;
        Ok(Vec::new())
    }

    /// Creates or updates an admin override (`recall_mode` / `priority`) for a repo memory file.
    async fn upsert_repo_memory_override(
        &self,
        input: crate::UpsertRepoMemoryOverride,
    ) -> BridgeResult<crate::RepoMemoryOverride> {
        let _ = input;
        Err(memories_unsupported())
    }

    /// Lists all admin repo-memory overrides for `project_slug`.
    async fn list_repo_memory_overrides(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<crate::RepoMemoryOverride>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Deletes an admin override for `(project_slug, repo_path)`. Returns `true` if a row existed.
    async fn delete_repo_memory_override(
        &self,
        project_slug: &str,
        repo_path: &str,
    ) -> BridgeResult<bool> {
        let _ = (project_slug, repo_path);
        Err(memories_unsupported())
    }

    // --- Context lifecycle hooks ---

    /// Atomically records or updates per-run context hook execution traces (deduplicating on
    /// `(project_slug, run_id, hook_id, phase)`), defensively scrubs secrets, and prunes old
    /// rows beyond [`crate::MAX_RUN_HOOK_TRACES_PER_PROJECT`] per project.
    async fn record_hook_traces(
        &self,
        entries: &[crate::RecordHookTrace],
    ) -> BridgeResult<Vec<crate::HookExecutionTrace>> {
        let _ = entries;
        Ok(Vec::new())
    }

    /// Lists persisted context hook execution traces for `run_id`, ordered chronologically.
    async fn list_run_hook_traces(
        &self,
        run_id: &str,
    ) -> BridgeResult<Vec<crate::HookExecutionTrace>> {
        let _ = run_id;
        Ok(Vec::new())
    }

    /// Lists persisted per-project context hook setting overrides for `project_slug`, ordered by
    /// `hook_id` ascending.
    async fn list_project_hook_settings(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<crate::ProjectHookSetting>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Creates or updates a per-project context hook setting override after validating `hook_id`
    /// and all numeric override bounds.
    async fn upsert_project_hook_setting(
        &self,
        project_slug: &str,
        hook_id: &str,
        patch: crate::UpdateProjectHookSetting,
    ) -> BridgeResult<crate::ProjectHookSetting> {
        let _ = (project_slug, hook_id, patch);
        Err(context_hooks_unsupported())
    }

    /// Deletes a per-project context hook setting override, returning `true` if a row existed.
    async fn delete_project_hook_setting(
        &self,
        project_slug: &str,
        hook_id: &str,
    ) -> BridgeResult<bool> {
        let _ = (project_slug, hook_id);
        Ok(false)
    }

    // --- Bridge Flows (workflows, blocks, drafts, runs, step events, trigger state) ---

    /// Lists Flows for `project_slug` filtered by `all | user | builtin`, merging the embedded
    /// built-in catalog, per-project enable/override rows, user flows, and legacy autopilots.
    async fn list_flows(
        &self,
        project_slug: &str,
        filter: crate::FlowListFilter,
    ) -> BridgeResult<Vec<crate::FlowRecord>> {
        let _ = (project_slug, filter);
        Ok(Vec::new())
    }

    /// Fetches a single Flow by `(project_slug, flow_id)` (resolving user, built-in, or legacy rows).
    async fn get_flow(
        &self,
        project_slug: &str,
        flow_id: &str,
    ) -> BridgeResult<Option<crate::FlowRecord>> {
        let _ = (project_slug, flow_id);
        Ok(None)
    }

    /// Creates or updates a Flow record and broadcasts [`HubEvent::FlowUpdated`].
    async fn upsert_flow(&self, input: crate::UpsertFlowInput) -> BridgeResult<crate::FlowRecord> {
        let _ = input;
        Err(flows_unsupported())
    }

    /// Enables or disables a Flow (including per-project overrides for built-in Flows).
    async fn set_flow_enabled(
        &self,
        project_slug: &str,
        flow_id: &str,
        enabled: bool,
    ) -> BridgeResult<crate::FlowRecord> {
        let _ = (project_slug, flow_id, enabled);
        Err(flows_unsupported())
    }

    /// Deletes a user Flow (or resets a built-in override) and broadcasts [`HubEvent::FlowDeleted`].
    async fn delete_flow(&self, project_slug: &str, flow_id: &str) -> BridgeResult<bool> {
        let _ = (project_slug, flow_id);
        Ok(false)
    }

    /// Clones a built-in Flow into an editable user Flow (`source = user`).
    async fn clone_builtin_flow(
        &self,
        project_slug: &str,
        builtin_id: &str,
        new_name: Option<&str>,
        new_id: Option<&str>,
        created_by: &str,
    ) -> BridgeResult<crate::FlowRecord> {
        let _ = (project_slug, builtin_id, new_name, new_id, created_by);
        Err(flows_unsupported())
    }

    /// Lists custom YAML+Markdown Flow blocks stored for `project_slug`.
    async fn list_flow_blocks(
        &self,
        project_slug: &str,
        kind: Option<crate::BlockKind>,
    ) -> BridgeResult<Vec<crate::StoredFlowBlock>> {
        let _ = (project_slug, kind);
        Ok(Vec::new())
    }

    /// Fetches a single custom YAML+Markdown Flow block by `(project_slug, block_id)`.
    async fn get_flow_block(
        &self,
        project_slug: &str,
        block_id: &str,
    ) -> BridgeResult<Option<crate::StoredFlowBlock>> {
        let _ = (project_slug, block_id);
        Ok(None)
    }

    /// Creates or updates a custom YAML+Markdown Flow block and broadcasts [`HubEvent::FlowBlockUpdated`].
    async fn upsert_flow_block(
        &self,
        input: crate::UpsertFlowBlockInput,
    ) -> BridgeResult<crate::StoredFlowBlock> {
        let _ = input;
        Err(flows_unsupported())
    }

    /// Deletes a custom YAML+Markdown Flow block, returning `true` if a row existed.
    async fn delete_flow_block(&self, project_slug: &str, block_id: &str) -> BridgeResult<bool> {
        let _ = (project_slug, block_id);
        Ok(false)
    }

    /// Creates a new conversational [`crate::FlowDraft`] session (`revision = 1`).
    async fn create_flow_draft(
        &self,
        input: crate::CreateFlowDraftInput,
    ) -> BridgeResult<crate::FlowDraft> {
        let _ = input;
        Err(flows_unsupported())
    }

    /// Fetches a [`crate::FlowDraft`] by ID.
    async fn get_flow_draft(&self, draft_id: &str) -> BridgeResult<Option<crate::FlowDraft>> {
        let _ = draft_id;
        Ok(None)
    }

    /// Lists active conversational [`crate::FlowDraft`] sessions for `project_slug`.
    async fn list_active_flow_drafts(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<crate::FlowDraft>> {
        let _ = project_slug;
        Ok(Vec::new())
    }

    /// Atomically applies [`crate::FlowPatchOp`]s against optimistic `base_revision`.
    /// Returns [`crate::BridgeError::Conflict`] when `base_revision` is stale.
    async fn apply_flow_draft_patch(
        &self,
        draft_id: &str,
        base_revision: u64,
        ops: &[crate::FlowPatchOp],
        actor_kind: crate::DraftActorKind,
        actor_id: &str,
    ) -> BridgeResult<(crate::FlowDraft, crate::FlowDraftPatchSummary)> {
        let _ = (draft_id, base_revision, ops, actor_kind, actor_id);
        Err(flows_unsupported())
    }

    /// Updates a [`crate::FlowDraft`]'s lifecycle status (`active | publishing | published | discarded`).
    async fn update_flow_draft_status(
        &self,
        draft_id: &str,
        status: crate::FlowDraftStatus,
        flow_id: Option<&str>,
    ) -> BridgeResult<crate::FlowDraft> {
        let _ = (draft_id, status, flow_id);
        Err(flows_unsupported())
    }

    /// Attaches a linked Bridge `ForumThread` ID to a [`crate::FlowDraft`].
    async fn set_flow_draft_thread_id(
        &self,
        draft_id: &str,
        thread_id: &str,
    ) -> BridgeResult<crate::FlowDraft> {
        let _ = (draft_id, thread_id);
        Err(flows_unsupported())
    }

    /// Records a new [`crate::FlowRun`] and broadcasts [`HubEvent::FlowRunUpdated`].
    async fn create_flow_run(
        &self,
        input: crate::CreateFlowRunInput,
    ) -> BridgeResult<crate::FlowRun> {
        let _ = input;
        Err(flows_unsupported())
    }

    /// Updates an existing [`crate::FlowRun`] and broadcasts [`HubEvent::FlowRunUpdated`].
    async fn update_flow_run(
        &self,
        run_id: &str,
        patch: crate::UpdateFlowRunInput,
    ) -> BridgeResult<crate::FlowRun> {
        let _ = (run_id, patch);
        Err(flows_unsupported())
    }

    /// Lists Flow runs matching `filter`, ordered newest-first.
    async fn list_flow_runs(
        &self,
        filter: crate::FlowRunFilter,
    ) -> BridgeResult<Vec<crate::FlowRun>> {
        let _ = filter;
        Ok(Vec::new())
    }

    /// Fetches a [`crate::FlowRun`] along with its chronological append-only step event log.
    async fn get_flow_run_with_events(
        &self,
        run_id: &str,
    ) -> BridgeResult<Option<crate::FlowRunWithEvents>> {
        let _ = run_id;
        Ok(None)
    }

    /// Appends a secret-redacted [`crate::FlowStepEvent`] and broadcasts [`HubEvent::FlowStepEventRecorded`].
    async fn append_flow_step_event(
        &self,
        input: crate::AppendFlowStepEventInput,
    ) -> BridgeResult<crate::FlowStepEvent> {
        let _ = input;
        Err(flows_unsupported())
    }

    /// Attaches a linked "Debug with Agent" thread ID to a [`crate::FlowRun`].
    async fn set_flow_run_debug_thread(
        &self,
        run_id: &str,
        thread_id: &str,
    ) -> BridgeResult<crate::FlowRun> {
        let _ = (run_id, thread_id);
        Err(flows_unsupported())
    }

    /// Assembles a complete, secret-redacted [`crate::FlowDebugContext`] for a failed/inspected run.
    async fn build_flow_run_debug_context(
        &self,
        run_id: &str,
        step_id: Option<&str>,
    ) -> BridgeResult<crate::FlowDebugContext> {
        let _ = (run_id, step_id);
        Err(flows_unsupported())
    }

    /// Fetches durable trigger cursor / deduplication state for `(flow_id, trigger_key)`.
    async fn get_flow_trigger_state(
        &self,
        flow_id: &str,
        trigger_key: &str,
    ) -> BridgeResult<Option<crate::FlowTriggerState>> {
        let _ = (flow_id, trigger_key);
        Ok(None)
    }

    /// Creates or updates durable trigger cursor / deduplication state.
    async fn upsert_flow_trigger_state(
        &self,
        state: crate::FlowTriggerState,
    ) -> BridgeResult<crate::FlowTriggerState> {
        let _ = state;
        Err(flows_unsupported())
    }

    /// Checks whether `dedupe_key` has already fired for `flow_id`.
    async fn has_fired_flow_dedupe_key(
        &self,
        flow_id: &str,
        dedupe_key: &str,
    ) -> BridgeResult<bool> {
        let _ = (flow_id, dedupe_key);
        Ok(false)
    }

    /// Counts `waiting_approval` and recent `failed` runs for the **Flows** tab badge (`needsYou.flows`).
    async fn count_needs_you_flows(
        &self,
        project_slug: Option<&str>,
    ) -> BridgeResult<crate::FlowNeedsYouCounts> {
        let _ = project_slug;
        Ok(crate::FlowNeedsYouCounts::default())
    }

    /// Computes UTC-day non-dry-run execution count, USD spend, cooldown remaining, and budget
    /// health (`ok | warning | exceeded`) for `(project_slug, flow_id)`.
    async fn get_flow_daily_usage(
        &self,
        project_slug: &str,
        flow_id: &str,
    ) -> BridgeResult<crate::FlowUsageSummary> {
        let _ = (project_slug, flow_id);
        Ok(crate::FlowUsageSummary::default())
    }

    /// Fetches the most recent real (non-dry-run) trigger event for `flow_id`, falling back to
    /// the latest real run in `project_slug` whose Flow uses `trigger_id` (powers "Dry Run with
    /// Last Real Event").
    async fn get_last_real_trigger_event(
        &self,
        project_slug: &str,
        flow_id: &str,
        trigger_id: &str,
    ) -> BridgeResult<Option<crate::FlowLastTriggerEvent>> {
        let _ = (project_slug, flow_id, trigger_id);
        Ok(None)
    }

    /// Appends a secret-redacted streaming trace entry to the latest step event for
    /// `(run_id, step_id)` and broadcasts [`HubEvent::FlowStepTraceAppended`].
    async fn append_flow_step_trace(
        &self,
        run_id: &str,
        step_id: &str,
        entry: serde_json::Value,
    ) -> BridgeResult<()> {
        let _ = (run_id, step_id, entry);
        Ok(())
    }

    /// Creates a closed-loop [`crate::FlowFixProposal`] for a failed Flow run and broadcasts
    /// [`HubEvent::FlowFixProposalUpdated`].
    async fn create_flow_fix_proposal(
        &self,
        input: crate::CreateFlowFixProposalInput,
    ) -> BridgeResult<crate::FlowFixProposal> {
        let _ = input;
        Err(flows_unsupported())
    }

    /// Fetches a [`crate::FlowFixProposal`] by ID.
    async fn get_flow_fix_proposal(
        &self,
        proposal_id: &str,
    ) -> BridgeResult<Option<crate::FlowFixProposal>> {
        let _ = proposal_id;
        Ok(None)
    }

    /// Lists [`crate::FlowFixProposal`] rows for `project_slug`, optionally scoped by `flow_id`
    /// and/or `run_id`, ordered newest-first.
    async fn list_flow_fix_proposals(
        &self,
        project_slug: &str,
        flow_id: Option<&str>,
        run_id: Option<&str>,
    ) -> BridgeResult<Vec<crate::FlowFixProposal>> {
        let _ = (project_slug, flow_id, run_id);
        Ok(Vec::new())
    }

    /// Updates status and verification/apply run links on an existing [`crate::FlowFixProposal`]
    /// and broadcasts [`HubEvent::FlowFixProposalUpdated`].
    async fn update_flow_fix_proposal(
        &self,
        proposal_id: &str,
        patch: crate::UpdateFlowFixProposalInput,
    ) -> BridgeResult<crate::FlowFixProposal> {
        let _ = (proposal_id, patch);
        Err(flows_unsupported())
    }

    /// Persists a pinned real-event [`crate::FlowTestFixture`] (secret-redacted).
    async fn create_flow_fixture(
        &self,
        input: crate::CreateFlowFixtureInput,
    ) -> BridgeResult<crate::FlowTestFixture> {
        let _ = input;
        Err(flows_unsupported())
    }

    /// Lists pinned [`crate::FlowTestFixture`] rows for `(project_slug, flow_id)`, newest-first.
    async fn list_flow_fixtures(
        &self,
        project_slug: &str,
        flow_id: &str,
    ) -> BridgeResult<Vec<crate::FlowTestFixture>> {
        let _ = (project_slug, flow_id);
        Ok(Vec::new())
    }

    /// Fetches a single [`crate::FlowTestFixture`] by ID.
    async fn get_flow_fixture(
        &self,
        fixture_id: &str,
    ) -> BridgeResult<Option<crate::FlowTestFixture>> {
        let _ = fixture_id;
        Ok(None)
    }

    /// Deletes a [`crate::FlowTestFixture`] by ID, returning `true` if a row was removed.
    async fn delete_flow_fixture(&self, fixture_id: &str) -> BridgeResult<bool> {
        let _ = fixture_id;
        Ok(false)
    }

    /// Lists recent succeeded historical execution samples for `(project_slug, block_id)` to
    /// drive One-Tap Crystallization readiness and golden-sample verification.
    async fn list_block_execution_samples(
        &self,
        project_slug: &str,
        block_id: &str,
        limit: usize,
    ) -> BridgeResult<Vec<crate::BlockExecutionSample>> {
        let _ = (project_slug, block_id, limit);
        Ok(Vec::new())
    }

    /// Lists persisted nested child [`crate::FlowRun`] rows whose `parent_run_id == parent_run_id`,
    /// ordered chronologically (`started_at ASC`).
    async fn list_child_flow_runs(&self, parent_run_id: &str) -> BridgeResult<Vec<crate::FlowRun>> {
        let _ = parent_run_id;
        Ok(Vec::new())
    }

    // --- Live event stream ---

    /// Subscribes to live [`HubEvent`] notifications for SSE streams and `bridge_wait`.
    fn subscribe(&self) -> broadcast::Receiver<HubEvent>;

    /// Broadcasts a live [`HubEvent`] to subscribers without mutating storage.
    fn emit_event(&self, _event: HubEvent) {}
}

fn calls_unsupported() -> crate::BridgeError {
    crate::BridgeError::Storage("voice calls are not implemented for this store".to_string())
}

fn memories_unsupported() -> crate::BridgeError {
    crate::BridgeError::Storage("project memories are not implemented for this store".to_string())
}

fn context_hooks_unsupported() -> crate::BridgeError {
    crate::BridgeError::Storage(
        "context hook settings are not implemented for this store".to_string(),
    )
}

fn flows_unsupported() -> crate::BridgeError {
    crate::BridgeError::Storage("flows are not implemented for this store".to_string())
}

fn goal_meetings_unsupported() -> crate::BridgeError {
    crate::BridgeError::Storage("goal meetings are not implemented for this store".to_string())
}
