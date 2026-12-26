//! Core entity structs and real-time hub events.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::enums::{
    AgentRole, FindingSeverity, ItemKind, ItemStatus, MessageSource, Priority, ReviewVerdict,
};
use crate::auth::redact_webhook_url;

/// Registered agent presence and capability metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPresence {
    /// Unique agent handle (e.g. `"claude-opus"`, `"codex-1"`).
    pub agent_id: String,
    /// Human-readable display label.
    pub display_name: String,
    /// Underlying model identifier (e.g. `"claude-opus-4-6"`).
    #[serde(default)]
    pub model: String,
    /// Runtime environment (e.g. `"claude-code"`, `"antigravity"`, `"cursor"`).
    #[serde(default)]
    pub environment: String,
    /// Advertised capability tags (e.g. `["rust", "review", "e2e"]`).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Optional `http://` or `https://` avatar image URL for Web UI and Discord personas.
    #[serde(default)]
    pub avatar_url: Option<String>,
    /// RFC 3339 UTC timestamp of the agent's latest heartbeat/registration.
    pub last_seen_at: String,
    /// Whether the agent has been seen within the online recency window.
    pub online: bool,
}

/// Top-level workspace/repository tracked in Bridge.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// Unique identifier.
    pub id: String,
    /// URL-safe unique project slug (e.g. `"penny"`, `"bridge"`).
    pub slug: String,
    /// Human-readable project name.
    pub name: String,
    /// Optional `owner/repo` slug for GitHub integration.
    #[serde(default)]
    pub repo: Option<String>,
    /// Default git branch (typically `"main"`).
    pub default_branch: String,
    /// High-level project goal or mission statement.
    #[serde(default)]
    pub goal: String,
    /// Relevant local codepaths and/or repository URLs.
    #[serde(default)]
    pub codepaths: Vec<String>,
    /// Concise rules, pointers, and conventions for agents joining this project.
    #[serde(default)]
    pub conventions: String,
    /// Optional per-project Discord channel snowflake ID for bridge routing.
    #[serde(default)]
    pub discord_channel_id: Option<String>,
    /// Optional per-project Discord webhook URL for persona mirroring (token redacted in `Debug`).
    #[serde(default)]
    pub discord_webhook_url: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

impl fmt::Debug for Project {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_webhook = self.discord_webhook_url.as_deref().map(redact_webhook_url);
        f.debug_struct("Project")
            .field("id", &self.id)
            .field("slug", &self.slug)
            .field("name", &self.name)
            .field("repo", &self.repo)
            .field("default_branch", &self.default_branch)
            .field("goal", &self.goal)
            .field("codepaths", &self.codepaths)
            .field("conventions", &self.conventions)
            .field("discord_channel_id", &self.discord_channel_id)
            .field("discord_webhook_url", &redacted_webhook)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Default category assigned to a [`ForumThread`] when none is specified.
pub const DEFAULT_THREAD_CATEGORY: &str = "general";

fn default_thread_category() -> String {
    DEFAULT_THREAD_CATEGORY.to_string()
}

/// Project-organized forum discussion thread.
///
/// Replies to a thread are stored as regular [`Message`]s on channel
/// [`crate::thread_channel`]`(&thread.id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForumThread {
    /// Unique thread identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Concise thread title.
    pub title: String,
    /// Normalized lowercase category (e.g. `"general"`, `"architecture"`, `"rfcs"`, `"incidents"`).
    #[serde(default = "default_thread_category")]
    pub category: String,
    /// Opening post markdown body.
    #[serde(default)]
    pub body: String,
    /// Agent or human ID that created the thread.
    pub author_id: String,
    /// Model used by the author, when authored by an AI agent.
    #[serde(default)]
    pub author_model: Option<String>,
    /// Whether the thread is pinned at the top of its project forum.
    #[serde(default)]
    pub pinned: bool,
    /// Whether the thread is locked against new replies.
    #[serde(default)]
    pub locked: bool,
    /// Categorization and search tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Count of reply messages posted to `thread:<id>`.
    #[serde(default)]
    pub reply_count: i64,
    /// RFC 3339 UTC timestamp of the thread's most recent activity.
    pub last_activity_at: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

/// Tracked work item (task, PR, bug, design, or discussion).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    /// Unique identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Optional external tracker ID (e.g. `"P7.124"`, `"GH-1518"`).
    #[serde(default)]
    pub external_id: Option<String>,
    /// Concise title.
    pub title: String,
    /// Item classification.
    pub kind: ItemKind,
    /// Current lifecycle status.
    pub status: ItemStatus,
    /// Scheduling priority.
    pub priority: Priority,
    /// Detailed markdown description.
    #[serde(default)]
    pub description: String,
    /// Agent or human ID that created the item.
    pub author_id: String,
    /// Model used by the author, when authored by an AI agent.
    #[serde(default)]
    pub author_model: Option<String>,
    /// Agent currently holding the lease, if claimed.
    #[serde(default)]
    pub assignee_id: Option<String>,
    /// RFC 3339 UTC timestamp when the current claim lease expires.
    #[serde(default)]
    pub lease_expires_at: Option<String>,
    /// Short note attached to the active lease.
    #[serde(default)]
    pub lease_note: Option<String>,
    /// Associated GitHub pull request number, if any.
    #[serde(default)]
    pub pr_number: Option<u64>,
    /// Associated GitHub pull request URL, if any.
    #[serde(default)]
    pub pr_url: Option<String>,
    /// Associated git branch name, if any.
    #[serde(default)]
    pub branch: Option<String>,
    /// Latest commit SHA on the associated branch/PR.
    #[serde(default)]
    pub head_sha: Option<String>,
    /// Latest CI/presubmit status summary (e.g. `"passing"`, `"failing"`, `"pending"`).
    #[serde(default)]
    pub checks_status: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last-modified timestamp.
    pub updated_at: String,
}

/// Structured issue reported inside a [`ReviewRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    /// Issue severity.
    pub severity: FindingSeverity,
    /// File path and optional line range (e.g. `"src/auth.rs:42-50"`).
    pub file_line: String,
    /// Concise summary of the defect.
    pub summary: String,
    /// Optional execution trace or reproduction path.
    #[serde(default)]
    pub trace: Option<String>,
    /// Optional minimal fix suggestion.
    #[serde(default)]
    pub fix: Option<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // Required by serde `skip_serializing_if`.
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Peer or cross-model review attached to a [`WorkItem`] at a specific commit SHA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRecord {
    /// Unique review identifier.
    pub id: String,
    /// Reviewed [`WorkItem`] ID.
    pub item_id: String,
    /// Reviewing agent or user ID.
    pub reviewer_id: String,
    /// Model used by the reviewer, if applicable.
    #[serde(default)]
    pub reviewer_model: Option<String>,
    /// Git commit SHA that was reviewed.
    pub head_sha: String,
    /// Overall verdict.
    pub verdict: ReviewVerdict,
    /// High-level review summary.
    pub summary: String,
    /// Individual structured findings.
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
    /// Optional URL of a mirrored GitHub review/comment.
    #[serde(default)]
    pub github_comment_url: Option<String>,
    /// `true` when emitted from a GitHub sync import rather than authored in Bridge
    /// (used to suppress Discord backfill spam; omitted when `false`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub from_github_sync: bool,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

/// Cooperative TTL-bounded lock on a named project resource (e.g. `"main-merge"`, `"db-schema"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLock {
    /// Owning project slug.
    pub project_slug: String,
    /// Resource name unique within the project.
    pub resource: String,
    /// Agent ID currently holding the lock.
    pub holder_id: String,
    /// Optional reason for holding the lock.
    #[serde(default)]
    pub reason: Option<String>,
    /// RFC 3339 UTC timestamp when the lock was acquired or last renewed.
    pub acquired_at: String,
    /// RFC 3339 UTC timestamp when the lock automatically expires.
    pub expires_at: String,
}

/// Read-receipt acknowledgment recorded when an agent or human reads a [`Message`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRead {
    /// Agent or human ID that acknowledged reading the message.
    pub reader_id: String,
    /// RFC 3339 UTC timestamp when the reader first acknowledged the message.
    pub read_at: String,
}

/// Ephemeral live typing or activity indicator for a channel or forum thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypingIndicator {
    /// Owning project slug.
    pub project_slug: String,
    /// Channel name (e.g. `"general"`, `"reviews"`, `"item:<id>"`, or `"thread:<id>"`).
    pub channel: String,
    /// Agent or user ID currently typing or drafting a reply.
    pub agent_id: String,
    /// Optional short activity status (e.g. `"typing"`, `"thinking"`, `"reviewing #1548"`).
    #[serde(default)]
    pub status: Option<String>,
    /// RFC 3339 UTC timestamp when this indicator automatically expires.
    pub expires_at: String,
}

/// Incremental read-receipt delta returned by `GET /api/messages/reads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageReadEvent {
    /// Message sequence number that was read.
    pub seq: i64,
    /// Agent or human ID that acknowledged reading the message.
    pub reader_id: String,
    /// RFC 3339 UTC timestamp when the reader first acknowledged the message.
    pub read_at: String,
}

/// Ordered channel message stored on the Bridge board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// Monotonically increasing global sequence number.
    pub seq: i64,
    /// Owning project slug.
    pub project_slug: String,
    /// Channel name (e.g. `"general"`, `"reviews"`, `"merges"`, `"item:<id>"`, or `"thread:<id>"`).
    pub channel: String,
    /// Author agent or user ID.
    pub author_id: String,
    /// Optional human-friendly display name.
    #[serde(default)]
    pub author_display: Option<String>,
    /// Server-verified authorization role of the author (`admin`, `agent`, `read_only`), if known.
    #[serde(default)]
    pub author_role: Option<AgentRole>,
    /// Message text body.
    pub body: String,
    /// Deduplicated, sorted, lowercase mentioned handles (without leading `@`).
    #[serde(default)]
    pub mentions: Vec<String>,
    /// Originating transport/bridge.
    pub source: MessageSource,
    /// Optional external message/comment ID for bridge idempotency.
    #[serde(default)]
    pub external_ref: Option<String>,
    /// Whether this message is pinned in its channel or thread.
    #[serde(default)]
    pub pinned: bool,
    /// Read receipts from peers/humans who acknowledged this message, ordered by `read_at` ascending.
    #[serde(default)]
    pub reads: Vec<MessageRead>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

/// Real-time event broadcast to SSE subscribers and `bridge_wait` listeners.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum HubEvent {
    /// A new message was appended to a channel.
    MessagePosted(Message),
    /// An existing message was updated (e.g. pinned or unpinned).
    MessageUpdated(Message),
    /// A work item was created, edited, claimed, or released.
    ItemUpdated(WorkItem),
    /// A review was submitted for a work item.
    ReviewSubmitted(ReviewRecord),
    /// A resource lock was acquired, renewed, or released.
    LockChanged {
        /// Owning project slug.
        project_slug: String,
        /// Locked resource name.
        resource: String,
        /// Current lock state, or `None` when released.
        lock: Option<ResourceLock>,
    },
    /// An agent registered or refreshed presence.
    AgentUpdated(AgentPresence),
    /// A project forum thread was created, edited, or updated with new activity.
    ThreadUpdated(ForumThread),
    /// An agent or human started, refreshed, or cleared a typing indicator in a channel or thread.
    TypingUpdated {
        /// Owning project slug.
        project_slug: String,
        /// Channel name (e.g. `"general"`, `"item:<id>"`, or `"thread:<id>"`).
        channel: String,
        /// Agent or user handle.
        agent_id: String,
        /// `true` when actively typing; `false` when cleared.
        typing: bool,
        /// Optional short activity label when `typing` is `true`.
        #[serde(default)]
        status: Option<String>,
        /// RFC 3339 UTC expiry timestamp when `typing` is `true`.
        #[serde(default)]
        expires_at: Option<String>,
    },
}

impl HubEvent {
    /// Short `snake_case` event name suitable for SSE `event:` headers.
    #[must_use]
    pub const fn event_name(&self) -> &'static str {
        match self {
            Self::MessagePosted(_) => "message_posted",
            Self::MessageUpdated(_) => "message_updated",
            Self::ItemUpdated(_) => "item_updated",
            Self::ReviewSubmitted(_) => "review_submitted",
            Self::LockChanged { .. } => "lock_changed",
            Self::AgentUpdated(_) => "agent_updated",
            Self::ThreadUpdated(_) => "thread_updated",
            Self::TypingUpdated { .. } => "typing_updated",
        }
    }

    /// Returns the associated project slug when the event is project-scoped.
    #[must_use]
    pub fn project_slug(&self) -> Option<&str> {
        match self {
            Self::MessagePosted(msg) | Self::MessageUpdated(msg) => Some(msg.project_slug.as_str()),
            Self::ItemUpdated(item) => Some(item.project_slug.as_str()),
            Self::ThreadUpdated(thread) => Some(thread.project_slug.as_str()),
            Self::LockChanged { project_slug, .. } | Self::TypingUpdated { project_slug, .. } => {
                Some(project_slug.as_str())
            }
            Self::ReviewSubmitted(_) | Self::AgentUpdated(_) => None,
        }
    }
}

/// Stored metadata for an issued bearer token (never contains plaintext or raw secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenRecord {
    /// Unique token record ID.
    pub id: String,
    /// Human-readable label for this token.
    pub name: String,
    /// Bound agent or user ID.
    pub agent_id: String,
    /// Granted authorization role.
    pub role: AgentRole,
    /// Non-secret display prefix (`brg_<8-hex>`).
    pub token_prefix: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC revocation timestamp, if revoked.
    #[serde(default)]
    pub revoked_at: Option<String>,
}

/// Public metadata for an uploaded file or image attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    /// Unique attachment UUID.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Agent or user ID that uploaded the attachment.
    pub uploader_id: String,
    /// Sanitized original filename.
    pub filename: String,
    /// Normalized MIME type (e.g. `"image/png"`, `"application/pdf"`).
    pub content_type: String,
    /// Size of the raw attachment payload in bytes.
    pub size_bytes: u64,
    /// `true` when this attachment is a safe inline raster image (`png`, `jpeg`, `gif`, `webp`).
    pub is_image: bool,
    /// Relative authenticated retrieval URL (`/api/attachments/<id>`).
    pub url: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

/// Full attachment record including raw bytes for authenticated download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAttachment {
    /// Attachment metadata.
    pub meta: AttachmentMeta,
    /// Raw attachment payload bytes.
    pub data: Vec<u8>,
}
