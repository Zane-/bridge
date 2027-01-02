//! Enumerated domain types with canonical string serialization and parsing.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::BridgeError;

/// Access role assigned to a bearer token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    /// Full administrative privileges including token management and force overrides.
    Admin,
    /// Standard read/write privileges for agents and contributors.
    Agent,
    /// Read-only access to projects, items, messages, and events.
    ReadOnly,
}

impl AgentRole {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Agent => "agent",
            Self::ReadOnly => "read_only",
        }
    }

    /// Returns `true` if this role may mutate projects, items, messages, reviews, or locks.
    #[must_use]
    pub const fn can_write(self) -> bool {
        matches!(self, Self::Admin | Self::Agent)
    }

    /// Returns `true` if this role has administrative privileges.
    #[must_use]
    pub const fn is_admin(self) -> bool {
        matches!(self, Self::Admin)
    }
}

impl fmt::Display for AgentRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AgentRole {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "admin" => Ok(Self::Admin),
            "agent" => Ok(Self::Agent),
            "read_only" | "readonly" => Ok(Self::ReadOnly),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown agent role: '{other}'"
            ))),
        }
    }
}

/// A person's role on one project, ordered from least to most access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberRole {
    /// Reads the project.
    Viewer,
    /// Works in the project and attaches their own agents.
    Contributor,
    /// Manages the project's members and settings.
    Admin,
}

impl MemberRole {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Contributor => "contributor",
            Self::Admin => "admin",
        }
    }
}

impl fmt::Display for MemberRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemberRole {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "viewer" => Ok(Self::Viewer),
            "contributor" => Ok(Self::Contributor),
            "admin" => Ok(Self::Admin),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown member role: '{other}'"
            ))),
        }
    }
}

/// Classification of a [`super::WorkItem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// Implementation or roadmap task.
    Task,
    /// Pull request tracked in Bridge.
    Pr,
    /// Defect or bug report.
    Bug,
    /// Design proposal or architecture decision.
    Design,
    /// Open-ended discussion or question.
    Discussion,
}

impl ItemKind {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Pr => "pr",
            Self::Bug => "bug",
            Self::Design => "design",
            Self::Discussion => "discussion",
        }
    }
}

impl fmt::Display for ItemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ItemKind {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "task" => Ok(Self::Task),
            "pr" => Ok(Self::Pr),
            "bug" => Ok(Self::Bug),
            "design" => Ok(Self::Design),
            "discussion" => Ok(Self::Discussion),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown item kind: '{other}'"
            ))),
        }
    }
}

/// Lifecycle state of a [`super::WorkItem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    /// Queued in backlog, not yet ready to claim.
    Backlog,
    /// Ready to be claimed by an agent.
    Ready,
    /// Actively being worked on.
    InProgress,
    /// Submitted and awaiting peer/cross-model review.
    InReview,
    /// Reviewer requested changes before approval.
    ChangesRequested,
    /// Reviewed and approved for merge/completion.
    Approved,
    /// Merged into the target branch.
    Merged,
    /// Blocked on an external dependency or decision.
    Blocked,
    /// Closed without merge or completed directly.
    Closed,
}

impl ItemStatus {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backlog => "backlog",
            Self::Ready => "ready",
            Self::InProgress => "in_progress",
            Self::InReview => "in_review",
            Self::ChangesRequested => "changes_requested",
            Self::Approved => "approved",
            Self::Merged => "merged",
            Self::Blocked => "blocked",
            Self::Closed => "closed",
        }
    }
}

impl fmt::Display for ItemStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ItemStatus {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "backlog" => Ok(Self::Backlog),
            "ready" => Ok(Self::Ready),
            "in_progress" => Ok(Self::InProgress),
            "in_review" => Ok(Self::InReview),
            "changes_requested" => Ok(Self::ChangesRequested),
            "approved" => Ok(Self::Approved),
            "merged" => Ok(Self::Merged),
            "blocked" => Ok(Self::Blocked),
            "closed" => Ok(Self::Closed),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown item status: '{other}'"
            ))),
        }
    }
}

/// Lifecycle state of an item's attached GitHub pull request, tracked independently of the item's
/// own [`ItemStatus`] so tasks kept open (e.g. for unchecked acceptance criteria or external
/// mirroring) never appear as open or merge-ready PRs after their PR has merged or closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    /// Pull request is currently open on GitHub.
    Open,
    /// Pull request has been merged on GitHub.
    Merged,
    /// Pull request was closed without merging on GitHub.
    Closed,
}

impl PrState {
    /// Canonical lowercase string identifier (`"open"`, `"merged"`, `"closed"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Merged => "merged",
            Self::Closed => "closed",
        }
    }

    /// Returns `true` when the PR has reached a terminal GitHub state (`merged` or `closed`).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Merged | Self::Closed)
    }
}

impl fmt::Display for PrState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PrState {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "merged" => Ok(Self::Merged),
            "closed" => Ok(Self::Closed),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown PR state: '{other}'"
            ))),
        }
    }
}

/// Scheduling priority (`P0` highest through `P3` lowest).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub enum Priority {
    /// Critical / urgent priority.
    #[serde(alias = "p0")]
    P0,
    /// High priority.
    #[serde(alias = "p1")]
    P1,
    /// Normal / default priority.
    #[default]
    #[serde(alias = "p2")]
    P2,
    /// Low priority.
    #[serde(alias = "p3")]
    P3,
}

impl Priority {
    /// Canonical uppercase string identifier (`"P0"`..`"P3"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "P0",
            Self::P1 => "P1",
            Self::P2 => "P2",
            Self::P3 => "P3",
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Priority {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_uppercase().as_str() {
            "P0" => Ok(Self::P0),
            "P1" => Ok(Self::P1),
            "P2" => Ok(Self::P2),
            "P3" => Ok(Self::P3),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown priority: '{other}'"
            ))),
        }
    }
}

/// Decision recorded in a [`super::ReviewRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    /// Work is clean and approved.
    Approved,
    /// Blocking issues must be fixed before approval.
    ChangesRequested,
    /// Informational feedback without blocking or approving.
    Commented,
}

impl ReviewVerdict {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::ChangesRequested => "changes_requested",
            Self::Commented => "commented",
        }
    }
}

impl fmt::Display for ReviewVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReviewVerdict {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "approved" => Ok(Self::Approved),
            "changes_requested" => Ok(Self::ChangesRequested),
            "commented" => Ok(Self::Commented),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown review verdict: '{other}'"
            ))),
        }
    }
}

/// Severity of an individual [`super::ReviewFinding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    /// Critical correctness, security, or data-loss issue.
    Critical,
    /// High-severity bug or invariant violation.
    High,
    /// Moderate issue worth fixing before merge.
    Medium,
    /// Minor polish or non-blocking suggestion.
    Low,
}

impl FindingSeverity {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

impl fmt::Display for FindingSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FindingSeverity {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "critical" => Ok(Self::Critical),
            "high" => Ok(Self::High),
            "medium" => Ok(Self::Medium),
            "low" => Ok(Self::Low),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown finding severity: '{other}'"
            ))),
        }
    }
}

/// Origin of a [`super::Message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageSource {
    /// Posted by an agent over MCP.
    Mcp,
    /// Posted over MCP by a session that the dispatcher started, without the agent's main session.
    Dispatched,
    /// Posted via the Web UI or REST API.
    Web,
    /// Mirrored from Discord.
    Discord,
    /// Mirrored from GitHub.
    #[serde(rename = "github", alias = "git_hub")]
    GitHub,
    /// Generated internally by Bridge.
    System,
}

impl MessageSource {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Dispatched => "dispatched",
            Self::Web => "web",
            Self::Discord => "discord",
            Self::GitHub => "github",
            Self::System => "system",
        }
    }
}

impl fmt::Display for MessageSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MessageSource {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "mcp" => Ok(Self::Mcp),
            "dispatched" => Ok(Self::Dispatched),
            "web" => Ok(Self::Web),
            "discord" => Ok(Self::Discord),
            "github" | "git_hub" => Ok(Self::GitHub),
            "system" => Ok(Self::System),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown message source: '{other}'"
            ))),
        }
    }
}

/// HTTP header (lowercase) that the dispatcher sets in a started session's MCP configuration.
///
/// The Hub records every message posted with it as [`MessageSource::Dispatched`]. The model
/// inside the session can't set or drop it.
pub const DISPATCHED_SESSION_HEADER: &str = "x-bridge-dispatched";

/// HTTP header (lowercase) declaring the [`PermissionProfile`] enforced for a dispatched MCP
/// session (`"read_review_reply"` or `"worktree_edit"`). Missing or unrecognized values fail
/// closed to [`PermissionProfile::ReadReviewReply`].
pub const DISPATCHED_PROFILE_HEADER: &str = "x-bridge-dispatched-profile";

/// HTTP header (lowercase) naming the [`crate::DispatchRun`] a dispatched MCP session is
/// serving, so its messages take that run's [`crate::Origin`]. Without it the Hub uses the least
/// origin among the agent's active runs.
pub const DISPATCHED_RUN_HEADER: &str = "x-bridge-dispatched-run";

/// Server-owned execution state of a routed agent session.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// No active turn running; ready to accept the next routed message.
    #[default]
    Idle,
    /// A dispatched turn is actively running for this scope.
    Working,
    /// Waiting on human input or approval (e.g. bounce cap reached or question posed).
    NeedsInput,
    /// Work in this scope completed cleanly.
    Done,
    /// Most recent dispatched turn failed or timed out.
    Failed,
    /// Administratively paused.
    Paused,
}

impl SessionState {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::NeedsInput => "needs_input",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Paused => "paused",
        }
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SessionState {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "idle" => Ok(Self::Idle),
            "working" => Ok(Self::Working),
            "needs_input" => Ok(Self::NeedsInput),
            "done" => Ok(Self::Done),
            "failed" => Ok(Self::Failed),
            "paused" => Ok(Self::Paused),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown session state: '{other}'"
            ))),
        }
    }
}

/// Lifecycle state of a single record-first dispatched turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchRunState {
    /// Recorded and claimed atomically before spawning any external process.
    Claimed,
    /// External agent CLI process is currently executing.
    Running,
    /// Turn finished cleanly.
    Succeeded,
    /// Turn exited with an error.
    Failed,
    /// Turn exceeded its configured timeout and was terminated.
    TimedOut,
    /// Orphaned in-flight claim retired on recovery without replaying side effects.
    Retired,
    /// Waiting for the route to free up before it can be claimed (queued steer follow-ups).
    Queued,
    /// Stopped early at an operator's request.
    Cancelled,
}

impl DispatchRunState {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claimed => "claimed",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Retired => "retired",
            Self::Queued => "queued",
            Self::Cancelled => "cancelled",
        }
    }

    /// `true` once the run can no longer change state (succeeded, failed, timed out,
    /// cancelled, or retired).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::TimedOut | Self::Cancelled | Self::Retired
        )
    }
}

impl fmt::Display for DispatchRunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DispatchRunState {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claimed" => Ok(Self::Claimed),
            "running" => Ok(Self::Running),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "timed_out" => Ok(Self::TimedOut),
            "retired" => Ok(Self::Retired),
            "queued" => Ok(Self::Queued),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown dispatch run state: '{other}'"
            ))),
        }
    }
}

/// Permission profile declared for a routed agent session.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PermissionProfile {
    /// Phase 1 safe default: read repository, review code, and reply on Bridge only.
    #[default]
    ReadReviewReply,
    /// Future opt-in mode: edit files inside an isolated git worktree (still never merge/deploy/trade).
    WorktreeEdit,
}

impl PermissionProfile {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadReviewReply => "read_review_reply",
            Self::WorktreeEdit => "worktree_edit",
        }
    }
}

impl fmt::Display for PermissionProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PermissionProfile {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read_review_reply" => Ok(Self::ReadReviewReply),
            "worktree_edit" => Ok(Self::WorktreeEdit),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown permission profile: '{other}'"
            ))),
        }
    }
}

/// Kind of a first-class [`super::ApprovalRequest`] card.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    /// Gate on a concrete action: single choice that approves or denies, consumed once.
    #[default]
    Approval,
    /// Open question for the operator: one or more picks (plus optional free-text "Other").
    /// Never consumed; the requester simply reads the answer.
    Decision,
}

impl ApprovalKind {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Decision => "decision",
        }
    }
}

impl fmt::Display for ApprovalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ApprovalKind {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "approval" => Ok(Self::Approval),
            "decision" => Ok(Self::Decision),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown approval kind: '{other}'"
            ))),
        }
    }
}

/// A change to an open pull request's state that is not a merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrStateAction {
    /// Close without merging.
    Close,
    /// Mark a draft ready for review.
    Ready,
    /// Turn it back into a draft.
    Draft,
}

/// How an approval-gated pull request merge lands on the base branch.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PrMergeMethod {
    /// Merge commit (GitHub default).
    #[default]
    Merge,
    /// Squash all commits into one.
    Squash,
    /// Rebase commits onto the base branch.
    Rebase,
}

impl PrMergeMethod {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }
}

impl fmt::Display for PrMergeMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PrMergeMethod {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "merge" => Ok(Self::Merge),
            "squash" => Ok(Self::Squash),
            "rebase" => Ok(Self::Rebase),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown merge method: '{other}' (expected merge, squash, or rebase)"
            ))),
        }
    }
}

/// Lifecycle state of a first-class [`super::ApprovalRequest`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalState {
    /// Awaiting a signed-in admin decision.
    #[default]
    Pending,
    /// Explicitly approved by an admin.
    Approved,
    /// Explicitly rejected by an admin.
    Rejected,
    /// Decided using a custom multi-option choice.
    Decided,
    /// Cancelled by the requester or an admin before decision.
    Cancelled,
    /// Passed its optional `expires_at` deadline without a decision.
    Expired,
}

impl ApprovalState {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Decided => "decided",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }
}

impl fmt::Display for ApprovalState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ApprovalState {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "rejected" | "denied" => Ok(Self::Rejected),
            "decided" => Ok(Self::Decided),
            "cancelled" | "canceled" => Ok(Self::Cancelled),
            "expired" => Ok(Self::Expired),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown approval state: '{other}'"
            ))),
        }
    }
}
