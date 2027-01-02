//! `SQLite`-backed persistence implementation of [`bridge_core::BridgeStore`] and
//! [`bridge_core::CachePersistenceStore`].

#![forbid(unsafe_code)]

mod agent_voices;
mod approvals;
mod attachments;
mod autopilots;
mod backup;
mod cache;
mod call_wrapup;
mod calls;
mod claim_guards;
mod context_hooks;
mod delegation;
mod dispatch;
mod files;
mod findings;
mod floor;
mod flows;
mod goal_checkins;
mod goal_meetings;
mod goals;
mod helpers;
mod invites;
mod items;
mod locks;
mod members;
mod memories;
mod messages;
mod milestones;
mod not_started;
mod notifications;
mod origin;
mod profiles;
mod projects;
mod proposals;
mod releases;
mod reports;
mod restart_drop;
mod reviews;
mod routing;
mod runs;
mod schema;
mod search;
mod skills;
mod store;
mod subagents;
mod task_sync;
mod threads;
mod tokens;
mod transcript;
mod verifications;
mod voice_health;
mod voice_settings;
mod wakeups;
mod work_queue;

pub use backup::{
    BackupDbSummary, BackupTableCounts, DiskAttachmentRef, ensure_database_not_in_use,
    is_valid_attachment_id, snapshot_database, sqlite_sidecar_path, verify_backup_database,
};
pub use store::{EVENT_CHANNEL_CAPACITY, SqliteStore};
