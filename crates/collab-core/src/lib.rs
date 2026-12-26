//! Core domain model, authentication helpers, configuration, and storage trait for Collab.

pub mod auth;
pub mod config;
pub mod error;
pub mod store;
pub mod time;
pub mod types;

pub use auth::{TOKEN_PREFIX, extract_mentions, generate_token, hash_token, verify_token_hash};
pub use config::{CollabConfig, DiscordConfig, GitHubConfig};
pub use error::{CollabError, CollabResult};
pub use store::{
    AcquireLock, ClaimItem, CollabStore, CreateItem, CreateThread, CreateToken, CreatedToken,
    DEFAULT_AGENT_ONLINE_TTL_SECS, DEFAULT_LEASE_SECS, DEFAULT_LOCK_TTL_SECS,
    DEFAULT_MESSAGE_LIMIT, ItemFilter, MAX_MESSAGE_LIMIT, PostMessage, ReadMessagesFilter,
    RegisterAgent, ReleaseItem, ReleaseLock, ReviewQueueFilter, SubmitReview, ThreadFilter,
    UpdateItem, UpdateThread, UpsertProject, thread_channel,
};
pub use time::{
    format_timestamp, is_expired, now_rfc3339, now_utc, parse_timestamp, rfc3339_after_secs,
    rfc3339_after_secs_from,
};
pub use types::{
    AgentPresence, AgentRole, DEFAULT_THREAD_CATEGORY, FindingSeverity, ForumThread, HubEvent,
    ItemKind, ItemStatus, Message, MessageSource, Priority, Project, ResourceLock, ReviewFinding,
    ReviewRecord, ReviewVerdict, TokenRecord, WorkItem,
};
