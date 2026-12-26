//! Core domain types shared across Collab crates.

mod enums;
mod models;

pub use enums::{
    AgentRole, FindingSeverity, ItemKind, ItemStatus, MessageSource, Priority, ReviewVerdict,
};
pub use models::{
    AgentPresence, DEFAULT_THREAD_CATEGORY, ForumThread, HubEvent, Message, Project, ResourceLock,
    ReviewFinding, ReviewRecord, TokenRecord, WorkItem,
};
