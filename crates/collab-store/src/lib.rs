//! `SQLite`-backed persistence implementation of [`collab_core::CollabStore`].

#![forbid(unsafe_code)]

mod helpers;
mod items;
mod locks;
mod messages;
mod projects;
mod reviews;
mod schema;
mod store;
mod threads;
mod tokens;

pub use store::{EVENT_CHANNEL_CAPACITY, SqliteStore};
