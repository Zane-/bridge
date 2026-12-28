//! Core domain types shared across Bridge crates.

mod enums;
mod models;

pub use enums::{
    AgentRole, ApprovalKind, ApprovalState, DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER,
    DISPATCHED_SESSION_HEADER, DispatchRunState, FindingSeverity, ItemKind, ItemStatus, MemberRole,
    MessageSource, PermissionProfile, PrMergeMethod, Priority, ReviewVerdict, SessionState,
};
pub use models::{
    AcceptanceCriterion, ActiveWaiter, AgentDispatchSettings, AgentPresence, ApprovalOption,
    ApprovalOptionInput, ApprovalOptionSpec, ApprovalRequest, AttachmentMeta, ChatSearchHit,
    ClaimDispatchOutcome, CreateInvite, CreatedInvite, DEFAULT_INVITE_TTL_SECS,
    DEFAULT_THREAD_CATEGORY, DelegationGrant, DispatchControl, DispatchRun, DriverCapabilities,
    ForumThread, HandoffPacket, HubEvent, LocalProjectDispatch, MAX_INVITE_TTL_SECS,
    MIN_INVITE_TTL_SECS, Member, Message, MessageRead, MessageReadEvent, Milestone,
    MilestoneCounts, MilestoneStatus, NotificationPreferences, Project, ProjectChannel,
    ProjectDispatchSettings, ProjectInvite, ProjectMembership, PushDevice, ReleaseSeen,
    ResourceLock, ReviewFinding, ReviewRecord, SearchHitKind, SearchScope, SessionRoute,
    StoredAttachment, ThreadFollow, TokenRecord, TypingIndicator, WorkItem,
};
