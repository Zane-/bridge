//! Core domain types shared across Bridge crates.

mod enums;
mod models;

pub use enums::{
    AgentRole, DispatchRunState, FindingSeverity, ItemKind, ItemStatus, MessageSource,
    PermissionProfile, Priority, ReviewVerdict, SessionState,
};
pub use models::{
    ActiveWaiter, AgentPresence, AttachmentMeta, ClaimDispatchOutcome, DEFAULT_THREAD_CATEGORY,
    DispatchControl, DispatchRun, DriverCapabilities, ForumThread, HubEvent, Message, MessageRead,
    MessageReadEvent, Project, ResourceLock, ReviewFinding, ReviewRecord, SessionRoute,
    StoredAttachment, TokenRecord, TypingIndicator, WorkItem,
};
