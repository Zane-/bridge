//! What a project member may use.
//!
//! The hub owner may use every REST route and MCP tool. A token that belongs to a member may
//! use only what a rule opens to it: anything without a rule is [`MemberAccess::OwnerOnly`].
//! A rule states the least project role needed; each handler's existing checks (write access,
//! hub admin, ownership) still apply on top.

use crate::types::MemberRole;

/// How the hub finds the one project a request concerns.
///
/// Except for [`ProjectFrom::Named`], the project comes from the stored row, never from what
/// the caller says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectFrom {
    /// The caller names the project, and the request acts on that project only.
    Named,
    /// The work item's row.
    Item,
    /// The forum thread's row.
    Thread,
    /// The message's row.
    Message,
    /// The attachment's row.
    Attachment,
    /// The approval card's row.
    Approval,
    /// The milestone's row, or the named project when creating one.
    Milestone,
    /// The goal's row, or the named project when creating one.
    Goal,
    /// The autopilot's row.
    Autopilot,
    /// The dispatch run's row.
    Run,
    /// The dispatch session route's row.
    Route,
    /// The verification run's row.
    Verification,
    /// The voice call's row.
    Call,
    /// The item, thread or channel a handoff packet is built from.
    HandoffTarget,
}

/// Who, besides the hub owner, may use a REST route or MCP tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberAccess {
    /// Members with at least this role on the project the request concerns.
    Project(ProjectFrom, MemberRole),
    /// Lists, streams and batches: each result or target must be in a project where the
    /// member has at least this role.
    MemberProjects(MemberRole),
    /// Only the caller's own data (presence, devices, preferences).
    OwnData,
    /// The hub owner only.
    OwnerOnly,
}

impl MemberAccess {
    /// The least project role the rule asks for, when it asks for one.
    #[must_use]
    pub const fn min_role(self) -> Option<MemberRole> {
        match self {
            Self::Project(_, role) | Self::MemberProjects(role) => Some(role),
            Self::OwnData | Self::OwnerOnly => None,
        }
    }
}
