//! Core domain types shared across Bridge crates.

mod enums;
mod models;

pub use enums::{
    AgentRole, FindingSeverity, ItemKind, ItemStatus, MessageSource, Priority, ReviewVerdict,
};
pub use models::{
    AgentPresence, AttachmentMeta, DEFAULT_THREAD_CATEGORY, ForumThread, HubEvent, Message,
    MessageRead, MessageReadEvent, Project, ResourceLock, ReviewFinding, ReviewRecord,
    StoredAttachment, TokenRecord, TypingIndicator, WorkItem,
};
