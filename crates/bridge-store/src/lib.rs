//! `SQLite`-backed persistence implementation of [`bridge_core::BridgeStore`].

#![forbid(unsafe_code)]

mod approvals;
mod attachments;
mod autopilots;
mod calls;
mod claim_guards;
mod delegation;
mod dispatch;
mod files;
mod findings;
mod goal_checkins;
mod goals;
mod helpers;
mod invites;
mod items;
mod locks;
mod members;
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
mod reviews;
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
mod wakeups;
mod work_queue;

pub use store::{EVENT_CHANNEL_CAPACITY, SqliteStore};
