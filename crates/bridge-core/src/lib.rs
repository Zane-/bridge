//! Core domain model, authentication helpers, configuration, and storage trait for Bridge.

pub mod auth;
pub mod config;
pub mod error;
pub mod github_repo;
pub mod handoff;
pub mod runs;
pub mod store;
pub mod time;
pub mod types;
pub mod verify;

pub use auth::{
    TOKEN_PREFIX, extract_mentions, generate_token, hash_token, redact_webhook_url,
    resolve_mentions_against_agents, validate_discord_webhook_url, validate_http_url,
    verify_token_hash,
};
pub use config::{BridgeConfig, DiscordConfig, GitHubConfig};
pub use error::{BridgeError, BridgeResult};
pub use github_repo::{
    CreateGitHubRepo, GITIGNORE_TEMPLATES, GitHubRepoInfo, LICENSES, RepoVisibility,
    is_valid_project_slug, slug_from_repo_name,
};
pub use handoff::{
    DEFAULT_HANDOFF_MAX_CHARS, HandoffScope, MAX_HANDOFF_MAX_CHARS, MIN_HANDOFF_MAX_CHARS,
    build_handoff_packet,
};
pub use runs::{
    AgentRunStats, EVENTS_TRUNCATED_REASON, MAX_RUN_EVENT_BATCH, MAX_RUN_EVENTS, MAX_STEER_CHARS,
    RunEvent, RunEventData, RunEventInput, RunUsage, SteerMode, SuccessRate, UsdCost,
};
pub use store::{
    AcquireLock, ApprovalFilter, BridgeStore, ChatSearchQuery, ClaimDispatch, ClaimItem,
    CompleteDispatchRun, CreateApproval, CreateAttachment, CreateItem, CreateMilestone,
    CreateThread, CreateToken, CreatedToken, DEFAULT_AGENT_ONLINE_TTL_SECS,
    DEFAULT_APPROVAL_TTL_SECS, DEFAULT_LEASE_SECS, DEFAULT_LOCK_TTL_SECS,
    DEFAULT_MCP_TYPING_TTL_SECS, DEFAULT_MESSAGE_LIMIT, DEFAULT_SEARCH_LIMIT,
    DEFAULT_TYPING_TTL_SECS, DEFAULT_WAITER_GRACE_SECS, DecideApproval, DispatchRouteFilter,
    DispatchRunFilter, ItemFilter, MAX_APPROVAL_TTL_SECS, MAX_ATTACHMENT_BYTES,
    MAX_DECISION_OPTIONS, MAX_DECISION_OTHER_CHARS, MAX_MESSAGE_LIMIT, MAX_SEARCH_LIMIT,
    MAX_TYPING_STATUS_LEN, MAX_TYPING_TTL_SECS, MIN_APPROVAL_TTL_SECS, PostMessage,
    ProjectDispatchSettingsPatch, ReadMessagesFilter, RegisterAgent, RegisterPushDevice,
    ReleaseItem, ReleaseLock, ReviewQueueFilter, SYSTEM_AUTHOR_ID, SetTyping, SubmitReview,
    THREAD_OP_EXTERNAL_REF_PREFIX, ThreadFilter, UpdateItem, UpdateMilestone,
    UpdateNotificationPreferences, UpdateThread, UpsertProject, WAKEUP_EXTERNAL_REF_PREFIX,
    thread_channel, thread_op_external_ref, validate_target_date,
};
pub use time::{
    format_timestamp, is_expired, now_rfc3339, now_utc, parse_timestamp, rfc3339_after_secs,
    rfc3339_after_secs_from,
};
pub use types::{
    AcceptanceCriterion, ActiveWaiter, AgentDispatchSettings, AgentPresence, AgentRole,
    ApprovalKind, ApprovalOption, ApprovalOptionInput, ApprovalOptionSpec, ApprovalRequest,
    ApprovalState, AttachmentMeta, ChatSearchHit, ClaimDispatchOutcome, DEFAULT_THREAD_CATEGORY,
    DISPATCHED_PROFILE_HEADER, DISPATCHED_SESSION_HEADER, DispatchControl, DispatchRun,
    DispatchRunState, DriverCapabilities, FindingSeverity, ForumThread, HandoffPacket, HubEvent,
    ItemKind, ItemStatus, LocalProjectDispatch, Message, MessageRead, MessageReadEvent,
    MessageSource, Milestone, MilestoneCounts, MilestoneStatus, NotificationPreferences,
    PermissionProfile, PrMergeMethod, Priority, Project, ProjectChannel, ProjectDispatchSettings,
    PushDevice, ReleaseSeen, ResourceLock, ReviewFinding, ReviewRecord, ReviewVerdict,
    SearchHitKind, SearchScope, SessionRoute, SessionState, StoredAttachment, ThreadFollow,
    TokenRecord, TypingIndicator, WorkItem,
};
pub use verify::{
    CreateVerificationRun, DEFAULT_VERIFY_TIMEOUT_SECS, MAX_VERIFY_SUITES, MAX_VERIFY_TIMEOUT_SECS,
    UpdateVerificationRun, VERIFY_LOG_TAIL_BYTES, VerificationFilter, VerificationRun,
    VerificationState, VerifySuite, is_full_commit_sha, normalize_verify_suites, tail_utf8,
};
