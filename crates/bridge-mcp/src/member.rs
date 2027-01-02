//! Applies the member access rules (see [`bridge_core::access`]) to one REST or MCP request.
//!
//! A request is read as its `(key, value)` pairs: path, query and body for REST, the arguments for
//! a tool. A member gets through only when every project, row and channel those pairs name is in
//! one project where they hold the rule's role.

use std::collections::{BTreeMap, BTreeSet};

use bridge_core::access::{MemberAccess, ProjectFrom};
use bridge_core::{
    BridgeError, BridgeResult, BridgeStore, GoalLinkKind, MemberRole, ReadMessagesFilter,
    SUBAGENT_CHANNEL_PREFIX,
};
use serde_json::Value;

use crate::reach::ProjectReach;

/// Who a member token belongs to and what that person may touch. Loaded on every request, so a
/// role change applies to the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberScope {
    /// Member that owns the token.
    pub member_id: String,
    /// The member's own label. They may have chosen it, so it never names an agent.
    pub display_name: String,
    /// Role per project slug.
    pub roles: BTreeMap<String, MemberRole>,
}

impl MemberScope {
    /// Loads what the member may touch now.
    ///
    /// # Errors
    /// Returns [`BridgeError::Forbidden`] for a revoked or unknown member, or a store error.
    pub async fn load(store: &dyn BridgeStore, member_id: &str) -> BridgeResult<Self> {
        let member = store
            .list_members()
            .await?
            .into_iter()
            .find(|member| member.id == member_id && member.revoked_at.is_none())
            .ok_or(BridgeError::Forbidden)?;
        let roles = store
            .list_project_memberships(Some(member_id), None)
            .await?
            .into_iter()
            .map(|membership| (membership.project_slug, membership.role))
            .collect();
        Ok(Self {
            member_id: member.id,
            display_name: member.display_name,
            roles,
        })
    }

    /// The projects where the member holds at least `needed`.
    #[must_use]
    pub fn reach(&self, needed: MemberRole) -> ProjectReach {
        ProjectReach::Only(
            self.roles
                .iter()
                .filter(|(_, role)| **role >= needed)
                .map(|(project, _)| project.clone())
                .collect(),
        )
    }
}

/// Item fields that report what is on GitHub. The hub reads them to build diffs from its own
/// checkout and to decide on auto-merge, so a member cannot write them.
pub const ITEM_GITHUB_FIELDS: &[&str] = &[
    "branch",
    "checks_status",
    "head_sha",
    "is_draft",
    "pr_number",
    "pr_url",
];

/// Milestone fields that start autonomous work queue handouts and stall wakeups. Only the hub
/// owner may set or change them.
pub const MILESTONE_ADMIN_FIELDS: &[&str] = &["auto_drive"];

/// Keys that name who is acting. A member may only name themselves.
const ACTOR_KEYS: &[&str] = &[
    "agent_id",
    "author_id",
    "holder_id",
    "reader_id",
    "reviewer_id",
];

/// Actor keys that only narrow a list under a [`MemberAccess::MemberProjects`] rule, such as the
/// runs of one agent. The handlers there record who is acting from the token or `reader_id`.
const LIST_FILTER_KEYS: &[&str] = &["agent_id", "reviewer_id"];

/// Text keys a member must leave blank.
const CLOSED_TEXT_KEYS: &[&str] = &[
    // Shown instead of the handle, so it could pose as someone else.
    "author_display",
    // Hub-wide dedup key: a match returns the other message, whichever project holds it.
    "external_ref",
];

/// Switches a member must leave unset or false.
const CLOSED_SWITCHES: &[&str] = &[
    // Starts autonomous work queue handouts and stall wakeups for a milestone.
    "auto_drive",
    // Creates a hub admin-managed triggered project skill directly (hub owner/admin only).
    "create_admin_skill",
    // Hides the item from later edits, as a mirrored external task does.
    "external_readonly",
    // Takes over a claim or lock that someone else holds.
    "force",
    // Permanently removes a project memory row (hub owner/admin only).
    "hard_delete",
    // Exposes hidden/archived or quarantined project memories (hub owner/admin only).
    "include_hidden",
    // Alias for `hard_delete` on project memory deletion.
    "permanent",
    // Comments with the hub owner's GitHub login.
    "post_to_github",
];

/// Keys that name the project outright. A caller whose operation reads the project from `slug`
/// passes it as `project_slug`; anywhere else `slug` is ignored by the handler, so it names nothing.
const PROJECT_KEYS: &[&str] = &["project", "project_slug"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Item,
    Thread,
    Message,
    Attachment,
    Approval,
    Milestone,
    Goal,
    GoalMeeting,
    GoalExperiment,
    Autopilot,
    Run,
    Route,
    Verification,
    Call,
}

/// Keys that point at a stored row, whatever the rule.
const fn referenced_row(key: &str) -> Option<Row> {
    match key.as_bytes() {
        b"item_id" | b"item_ids" | b"parent_id" | b"blocked_by" => Some(Row::Item),
        b"thread_id" => Some(Row::Thread),
        b"seq" | b"seqs" | b"trigger_seq" | b"coalesced_seqs" => Some(Row::Message),
        b"attachment_id" | b"attachment_ids" => Some(Row::Attachment),
        b"approval_id" => Some(Row::Approval),
        b"milestone_id" => Some(Row::Milestone),
        b"goal_id" => Some(Row::Goal),
        b"meeting_id" => Some(Row::GoalMeeting),
        b"experiment_id" => Some(Row::GoalExperiment),
        b"verification_run_id" => Some(Row::Verification),
        b"call_id" => Some(Row::Call),
        _ => None,
    }
}

/// The kind of row a goal link's `target_id` points at, read from the `target_kind` beside it.
fn link_target_row(fields: &[(String, Value)]) -> BridgeResult<Row> {
    let mut kinds = fields.iter().filter(|(key, _)| key == "target_kind");
    // Exactly one, so the kind checked here is the kind the handler uses.
    let (Some((_, kind)), None) = (kinds.next(), kinds.next()) else {
        return Err(BridgeError::Forbidden);
    };
    match kind.as_str().map(str::parse) {
        Some(Ok(GoalLinkKind::Item)) => Ok(Row::Item),
        Some(Ok(GoalLinkKind::Milestone)) => Ok(Row::Milestone),
        Some(Ok(GoalLinkKind::Thread)) => Ok(Row::Thread),
        _ => Err(BridgeError::Forbidden),
    }
}

/// The row a bare `id` (REST path) stands for under a rule.
const fn anchor_row(from: ProjectFrom) -> Option<Row> {
    match from {
        ProjectFrom::Named | ProjectFrom::HandoffTarget => None,
        ProjectFrom::Item => Some(Row::Item),
        ProjectFrom::Thread => Some(Row::Thread),
        ProjectFrom::Message => Some(Row::Message),
        ProjectFrom::Attachment => Some(Row::Attachment),
        ProjectFrom::Approval => Some(Row::Approval),
        ProjectFrom::Milestone => Some(Row::Milestone),
        ProjectFrom::Goal => Some(Row::Goal),
        ProjectFrom::Autopilot => Some(Row::Autopilot),
        ProjectFrom::Run => Some(Row::Run),
        ProjectFrom::Route => Some(Row::Route),
        ProjectFrom::Verification => Some(Row::Verification),
        ProjectFrom::Call => Some(Row::Call),
    }
}

fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        _ => false,
    }
}

fn is_unset(value: &Value) -> bool {
    is_blank(value) || matches!(value, Value::Bool(false)) || value.as_str() == Some("false")
}

fn names(value: &Value, allowed: &[&str]) -> bool {
    is_blank(value)
        || value.as_str().is_some_and(|text| {
            allowed
                .iter()
                .any(|name| text.trim().eq_ignore_ascii_case(name.trim()))
        })
}

/// Item lists take `milestone_id=none` to mean unscheduled items, so there it names no row.
fn is_no_milestone(key: &str, value: &Value) -> bool {
    key == "milestone_id"
        && value
            .as_str()
            .is_some_and(|text| text.trim().eq_ignore_ascii_case("none"))
}

/// A dispatch claim that no message triggered sends `trigger_seq: 0`, so there it names no row.
fn is_no_trigger(key: &str, value: &Value) -> bool {
    key == "trigger_seq" && value.as_i64() == Some(0)
}

/// Refuses values a member may not send, whichever project they are working in. A call session
/// that is acting is held to these too.
pub(crate) fn check_values(
    handle: &str,
    fields: &[(String, Value)],
    locked: &[&str],
    filters: &[&str],
) -> BridgeResult<()> {
    for (key, value) in fields {
        let key = key.as_str();
        let allowed = if ACTOR_KEYS.contains(&key) && !filters.contains(&key) {
            // Handles are case-sensitive in the store, so `Sam` would be a second agent beside `sam`.
            is_blank(value) || value.as_str().map(str::trim) == Some(handle.trim())
        } else if key == "display_name" {
            // Mentions resolve against display names, so any other name would capture them. That
            // includes the member's own, which they chose when they joined: it may match the hub
            // owner or another agent.
            names(value, &[handle])
        } else if key == "source" {
            // `web` is the app's message source; `hypothesis` is unmeasured goal evidence.
            names(value, &["web", "hypothesis"])
        } else if locked.contains(&key) {
            // Null only: a blank or false value would still overwrite what is stored.
            value.is_null()
        } else if CLOSED_TEXT_KEYS.contains(&key) {
            is_blank(value)
        } else if CLOSED_SWITCHES.contains(&key) {
            is_unset(value)
        } else {
            true
        };
        if !allowed {
            return Err(BridgeError::Forbidden);
        }
    }
    Ok(())
}

async fn message_project(store: &dyn BridgeStore, seq: i64) -> BridgeResult<Option<String>> {
    if seq <= 0 {
        return Ok(None);
    }
    let found = store
        .read_messages(ReadMessagesFilter {
            since: Some(seq - 1),
            limit: Some(1),
            ..Default::default()
        })
        .await?;
    Ok(found
        .into_iter()
        .find(|message| {
            message.seq == seq && !message.channel.trim().starts_with(SUBAGENT_CHANNEL_PREFIX)
        })
        .map(|message| message.project_slug))
}

/// The project that holds a stored row, or `None` when there is no such row.
async fn row_project(store: &dyn BridgeStore, row: Row, id: &str) -> BridgeResult<Option<String>> {
    let found = match row {
        Row::Item => store.get_item(id).await?.map(|r| r.project_slug),
        Row::Thread => Some(store.get_thread(id).await?.project_slug),
        Row::Message => match id.parse() {
            Ok(seq) => message_project(store, seq).await?,
            Err(_) => None,
        },
        Row::Attachment => Some(store.get_attachment(id).await?.meta.project_slug),
        Row::Approval => store.get_approval(id).await?.map(|r| r.project_slug),
        Row::Milestone => store.get_milestone(id).await?.map(|r| r.project_slug),
        Row::Goal => store.get_goal(id).await?.map(|r| r.project_slug),
        Row::GoalMeeting => store.get_goal_meeting(id).await?.map(|r| r.project_slug),
        Row::GoalExperiment => store.get_goal_experiment(id).await?.map(|r| r.project_slug),
        Row::Autopilot => store.get_autopilot_rule(id).await?.map(|r| r.project_slug),
        Row::Run => store
            .get_dispatch_run(id)
            .await?
            .filter(|r| !r.scope_key.trim().starts_with(SUBAGENT_CHANNEL_PREFIX))
            .map(|r| r.project_slug),
        Row::Route => store
            .get_session_route(id)
            .await?
            .filter(|r| !r.scope_key.trim().starts_with(SUBAGENT_CHANNEL_PREFIX))
            .map(|r| r.project_slug),
        Row::Verification => store
            .get_verification_run(id)
            .await?
            .map(|r| r.project_slug),
        Row::Call => store.get_call(id).await?.map(|c| c.project_slug),
    };
    Ok(found)
}

/// The text of a reference: `None` when unset, an error for anything that isn't an ID.
fn reference_id(value: &Value) -> BridgeResult<Option<String>> {
    match value {
        _ if is_blank(value) => Ok(None),
        Value::String(text) => Ok(Some(text.trim().to_string())),
        Value::Number(number) => Ok(Some(number.to_string())),
        _ => Err(BridgeError::Forbidden),
    }
}

/// Collects the projects a request reaches, and whether it names what the rule is about.
async fn reached_projects(
    store: &dyn BridgeStore,
    from: ProjectFrom,
    fields: &[(String, Value)],
) -> BridgeResult<(BTreeSet<String>, bool)> {
    let mut projects = BTreeSet::new();
    let mut anchored = false;
    let mut rows: Vec<(Row, String)> = Vec::new();

    for (key, value) in fields {
        let key = key.as_str();
        if PROJECT_KEYS.contains(&key) {
            if value.is_null() {
                continue;
            }
            // Compared exactly, so a blank or padded name matches no membership.
            let slug = value.as_str().ok_or(BridgeError::Forbidden)?;
            projects.insert(slug.to_string());
            anchored |= matches!(
                from,
                ProjectFrom::Named
                    | ProjectFrom::Milestone
                    | ProjectFrom::Goal
                    | ProjectFrom::HandoffTarget
            );
        } else if key == "channel" {
            let channel = value.as_str().map_or("", str::trim);
            if let Some(id) = channel.strip_prefix("item:") {
                rows.push((Row::Item, id.to_string()));
            } else if let Some(id) = channel.strip_prefix("thread:") {
                rows.push((Row::Thread, id.to_string()));
            }
        } else if key == "target_id" && from == ProjectFrom::Goal {
            if let Some(id) = reference_id(value)? {
                rows.push((link_target_row(fields)?, id));
            }
        } else {
            let (row, is_anchor) = if key == "id" {
                (anchor_row(from), true)
            } else {
                let row = referenced_row(key);
                let is_anchor = row.is_some_and(|row| match from {
                    ProjectFrom::HandoffTarget => key == "item_id" || key == "thread_id",
                    ProjectFrom::Goal => matches!(row, Row::Goal | Row::GoalMeeting),
                    _ => {
                        anchor_row(from) == Some(row)
                            && !matches!(key, "parent_id" | "blocked_by" | "item_ids")
                    }
                });
                (row, is_anchor)
            };
            let Some(row) = row.filter(|_| !is_no_trigger(key, value)) else {
                continue;
            };
            let values = match value {
                Value::Array(many) => many.iter().collect(),
                one => vec![one],
            };
            for value in values {
                if let Some(id) = reference_id(value)? {
                    anchored |= is_anchor;
                    rows.push((row, id));
                }
            }
        }
    }

    for (row, id) in rows {
        match row_project(store, row, &id).await {
            Ok(Some(project)) => {
                projects.insert(project);
            }
            // A missing row answers like someone else's, so IDs cannot be probed.
            Ok(None) | Err(BridgeError::NotFound(_)) => return Err(BridgeError::Forbidden),
            Err(err) => return Err(err),
        }
    }
    Ok((projects, anchored))
}

/// Holds a turn the hub owner didn't start to `projects`. Unlike a member's request, it keeps the
/// agent's own permissions there.
///
/// A list or stream rule checks only what the request names; its handler has to filter what it
/// returns through [`crate::reach`].
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] when the request reaches outside `projects` or `projects` is
/// empty, or a store error.
pub async fn authorize_held_turn(
    store: &dyn BridgeStore,
    projects: &BTreeSet<String>,
    access: MemberAccess,
    fields: &[(String, Value)],
) -> BridgeResult<()> {
    // Lists that name no project would pass the checks below and still show the agent roster.
    if projects.is_empty() {
        return Err(BridgeError::Forbidden);
    }
    // A match on the hub-wide dedup key returns the other message, whichever project holds it.
    if fields
        .iter()
        .any(|(key, value)| key == "external_ref" && !is_blank(value))
    {
        return Err(BridgeError::Forbidden);
    }
    let from = match access {
        MemberAccess::Project(from, _) => from,
        _ => ProjectFrom::Named,
    };
    let is_list = matches!(access, MemberAccess::MemberProjects(_));
    let named: Vec<_> = fields
        .iter()
        .filter(|(key, value)| !(is_list && is_no_milestone(key, value)))
        .cloned()
        .collect();
    let (reached, anchored) = reached_projects(store, from, &named).await?;
    let allowed = match access {
        MemberAccess::OwnData | MemberAccess::MemberProjects(_) => true,
        MemberAccess::Project(..) => anchored,
        // The git, merge and verify tools: each has to say which project, one way or another.
        MemberAccess::OwnerOnly => !reached.is_empty(),
    };
    if allowed && reached.iter().all(|project| projects.contains(project)) {
        Ok(())
    } else {
        Err(BridgeError::Forbidden)
    }
}

/// Lets a member's request through only if `access` opens it to them.
///
/// `handle` is the token's agent handle and `locked` lists fields this operation may not set.
///
/// A [`MemberAccess::MemberProjects`] rule checks only what the request names. Its handler has to
/// filter what it returns through [`crate::reach`].
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] when the request is not open to this member, or a store
/// error.
pub async fn authorize_member(
    store: &dyn BridgeStore,
    handle: &str,
    scope: &MemberScope,
    access: MemberAccess,
    fields: &[(String, Value)],
    locked: &[&str],
) -> BridgeResult<()> {
    let allowed = match access {
        MemberAccess::OwnData => {
            check_values(handle, fields, locked, &[])?;
            true
        }
        MemberAccess::Project(from, needed) => {
            check_values(handle, fields, locked, &[])?;
            let (projects, anchored) = reached_projects(store, from, fields).await?;
            let mut projects = projects.into_iter();
            match (anchored, projects.next(), projects.next()) {
                (true, Some(project), None) => scope.reach(needed).includes(&project),
                _ => false,
            }
        }
        MemberAccess::MemberProjects(needed) => {
            check_values(handle, fields, locked, LIST_FILTER_KEYS)?;
            let named: Vec<_> = fields
                .iter()
                .filter(|(key, value)| !is_no_milestone(key, value))
                .cloned()
                .collect();
            let (projects, _) = reached_projects(store, ProjectFrom::Named, &named).await?;
            let reach = scope.reach(needed);
            projects.iter().all(|project| reach.includes(project))
        }
        MemberAccess::OwnerOnly => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(BridgeError::Forbidden)
    }
}
