//! Core domain model, authentication helpers, configuration, and storage trait for Bridge.

pub mod approval_proof;
pub mod auth;
pub mod config;
pub mod error;
pub mod handoff;
pub mod store;
pub mod time;
pub mod types;

pub use approval_proof::{
    APPROVAL_PROOF_CHALLENGE_TTL_SECS, ApprovalProof, ApprovalProofChallenge, ApprovalProofConfig,
    ApprovalProofInfo, ApprovalProofKeyConfig, ApprovalProofKeyInfo, ApprovalProofPolicy,
    ApprovalProofStatus, ApprovalProofSummary, ProofDecision, ProofRejection, StartApprovalProof,
    VerifiedAssertion, describe_proof_key, generate_proof_nonce, proof_key_toml,
};
pub use auth::{
    TOKEN_PREFIX, extract_mentions, generate_token, hash_token, redact_webhook_url,
    resolve_mentions_against_agents, validate_discord_webhook_url, validate_http_url,
    verify_token_hash,
};
pub use config::{BridgeConfig, DiscordConfig, GitHubConfig};
pub use error::{BridgeError, BridgeResult};
pub use handoff::{
    DEFAULT_HANDOFF_MAX_CHARS, HandoffScope, MAX_HANDOFF_MAX_CHARS, MIN_HANDOFF_MAX_CHARS,
    build_handoff_packet,
};
pub use store::{
    AcquireLock, ApprovalFilter, BridgeStore, ClaimDispatch, ClaimItem, CompleteDispatchRun,
    CreateApproval, CreateAttachment, CreateItem, CreateThread, CreateToken, CreatedToken,
    DEFAULT_AGENT_ONLINE_TTL_SECS, DEFAULT_APPROVAL_TTL_SECS, DEFAULT_LEASE_SECS,
    DEFAULT_LOCK_TTL_SECS, DEFAULT_MCP_TYPING_TTL_SECS, DEFAULT_MESSAGE_LIMIT,
    DEFAULT_TYPING_TTL_SECS, DEFAULT_WAITER_GRACE_SECS, DecideApproval, DispatchRouteFilter,
    ItemFilter, MAX_APPROVAL_TTL_SECS, MAX_ATTACHMENT_BYTES, MAX_MESSAGE_LIMIT,
    MAX_TYPING_STATUS_LEN, MAX_TYPING_TTL_SECS, MIN_APPROVAL_TTL_SECS, PostMessage,
    ReadMessagesFilter, RegisterAgent, ReleaseItem, ReleaseLock, ReviewQueueFilter, SetTyping,
    SubmitReview, THREAD_OP_EXTERNAL_REF_PREFIX, ThreadFilter, UpdateItem, UpdateThread,
    UpsertProject, thread_channel, thread_op_external_ref,
};
pub use time::{
    format_timestamp, is_expired, now_rfc3339, now_utc, parse_timestamp, rfc3339_after_secs,
    rfc3339_after_secs_from,
};
pub use types::{
    AcceptanceCriterion, ActiveWaiter, AgentDispatchSettings, AgentPresence, AgentRole,
    ApprovalOption, ApprovalOptionInput, ApprovalRequest, ApprovalState, AttachmentMeta,
    ClaimDispatchOutcome, DEFAULT_THREAD_CATEGORY, DISPATCHED_PROFILE_HEADER,
    DISPATCHED_SESSION_HEADER, DispatchControl, DispatchRun, DispatchRunState, DriverCapabilities,
    FindingSeverity, ForumThread, HandoffPacket, HubEvent, ItemKind, ItemStatus, Message,
    MessageRead, MessageReadEvent, MessageSource, PermissionProfile, Priority, Project,
    ReleaseSeen, ResourceLock, ReviewFinding, ReviewRecord, ReviewVerdict, SessionRoute,
    SessionState, StoredAttachment, ThreadFollow, TokenRecord, TypingIndicator, WorkItem,
};
