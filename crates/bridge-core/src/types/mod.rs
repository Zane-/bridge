//! Core domain types shared across Bridge crates.

mod enums;
mod findings;
mod models;

pub use enums::{
    AgentRole, ApprovalKind, ApprovalState, DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER,
    DISPATCHED_SESSION_HEADER, DispatchRunState, FindingSeverity, ItemKind, ItemStatus, MemberRole,
    MessageSource, PermissionProfile, PrMergeMethod, PrState, PrStateAction, Priority,
    ReviewVerdict, SessionState,
};
pub use findings::{FindingState, FindingUpdate, MAX_FINDING_NOTE_CHARS};
pub use models::{
    AcceptanceCriterion, ActiveWaiter, AgentDispatchSettings, AgentPresence, ApprovalOption,
    ApprovalOptionInput, ApprovalOptionSpec, ApprovalRequest, AttachmentMeta, ChatSearchHit,
    ClaimDispatchOutcome, CreateInvite, CreatedInvite, DEFAULT_DAILY_STALL_WAKEUP_CAP,
    DEFAULT_INVITE_TTL_SECS, DEFAULT_THREAD_CATEGORY, DefaultBranchChecks, DelegationGrant,
    DispatchControl, DispatchRun, DriverCapabilities, ForumThread, HUB_OWNER_GRANTEE,
    HandoffPacket, HubEvent, LocalProjectDispatch, MAX_AGENT_AVATAR_BYTES,
    MAX_DAILY_STALL_WAKEUP_CAP, MAX_INVITE_TTL_SECS, MAX_MEMBER_HANDLE_LEN, MAX_MEMBER_HANDLES,
    MAX_MEMBER_NAME_LEN, MAX_MEMBER_TOKENS, MAX_PROFILE_AVATAR_BYTES, MAX_PROFILE_DISPLAY_NAME_LEN,
    MAX_PROJECT_ICON_BYTES, MERGE_APPROVAL_ACTION_KINDS, MIN_INVITE_TTL_SECS, Member,
    MemberWorkGrant, Message, MessageRead, MessageReadEvent, Milestone, MilestoneCounts,
    MilestoneStatus, NotificationPreferences, Project, ProjectChannel, ProjectDispatchSettings,
    ProjectInvite, ProjectMembership, PushDevice, RedeemInvite, ReleaseSeen, ResourceLock,
    ReviewFinding, ReviewRecord, SearchHitKind, SearchScope, SessionRoute, StallKind, StalledItem,
    StoredAgentAvatar, StoredAttachment, StoredProjectIcon, StoredUserAvatar,
    THREAD_CATEGORY_FLOWS, THREAD_CATEGORY_GOALS, THREAD_CATEGORY_MILESTONES,
    THREAD_TAG_FLOW_DEBUG, THREAD_TAG_FLOW_DRAFT, THREAD_TAG_GOAL_DRAFT, ThreadFollow,
    ThreadWakeMode, TokenRecord, TypingIndicator, UserProfile, WorkItem,
    extract_merge_approval_pr_number, extract_pr_number_from_target,
    has_unchecked_acceptance_criteria, is_merge_approval_action_kind,
    is_pr_close_or_merge_decision, reconcilable_pr_number,
};
