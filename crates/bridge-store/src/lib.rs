//! `SQLite`-backed persistence implementation of [`bridge_core::BridgeStore`].

#![forbid(unsafe_code)]

mod approvals;
mod attachments;
mod autopilots;
mod delegation;
mod dispatch;
mod files;
mod goal_checkins;
mod goals;
mod helpers;
mod invites;
mod items;
mod locks;
mod members;
mod messages;
mod milestones;
mod notifications;
mod origin;
mod projects;
mod releases;
mod reports;
mod reviews;
mod runs;
mod schema;
mod search;
mod skills;
mod store;
mod threads;
mod tokens;
mod verifications;
mod wakeups;

pub use store::{EVENT_CHANNEL_CAPACITY, SqliteStore};
