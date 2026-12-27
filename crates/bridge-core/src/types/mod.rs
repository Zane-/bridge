//! Core domain types shared across Bridge crates.

mod enums;
mod models;

pub use enums::{
    AgentRole, ApprovalKind, ApprovalState, DISPATCHED_PROFILE_HEADER, DISPATCHED_SESSION_HEADER,
    DispatchRunState, FindingSeverity, ItemKind, ItemStatus, MessageSource, PermissionProfile,
    PrMergeMethod, Priority, ReviewVerdict, SessionState,
};
pub use models::{
    AcceptanceCriterion, ActiveWaiter, AgentDispatchSettings, AgentPresence, ApprovalOption,
    ApprovalOptionInput, ApprovalOptionSpec, ApprovalRequest, AttachmentCategory, AttachmentFilter,
    AttachmentMeta, AttachmentReference, ChatSearchHit, ClaimDispatchOutcome,
    DEFAULT_THREAD_CATEGORY, DispatchControl, DispatchRun, DriverCapabilities, ForumThread,
    HandoffPacket, HubEvent, IndexedAttachment, LocalProjectDispatch, Message, MessageRead,
    MessageReadEvent, Milestone, MilestoneCounts, MilestoneStatus, NotificationPreferences,
    Project, ProjectChannel, ProjectDispatchSettings, PushDevice, ReleaseSeen, ResourceLock,
    ReviewFinding, ReviewRecord, SearchHitKind, SearchScope, SessionRoute, StoredAttachment,
    ThreadFollow, TokenRecord, TypingIndicator, WorkItem,
};
