//! MCP tool handlers for first-class approval/decision requests.
//!
//! Agents may request, inspect by ID, list, consume (one-time after approval), and cancel their
//! own pending approvals; deciding requires a signed-in human `Admin` session via REST
//! (`POST /api/approvals/{id}/decide`).

use std::str::FromStr;

use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalKind, ApprovalOptionInput, ApprovalState, BridgeError,
    CreateApproval, MemberRole, PINNED_BUDGET_DECISION_ACTION_KIND,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::reach;
use crate::state::{McpCaller, McpState};
use crate::tools::dispatched_run::resolve_active_worktree_runs;
use crate::tools::{parse_args, require_non_empty};

#[derive(Debug, Deserialize)]
struct ApprovalRequestArgs {
    #[serde(alias = "project_slug")]
    project: String,
    #[serde(default = "default_channel")]
    channel: String,
    #[serde(default)]
    kind: ApprovalKind,
    #[serde(default)]
    action_kind: String,
    title: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    multi_select: bool,
    #[serde(default)]
    min_selections: Option<u32>,
    #[serde(default)]
    max_selections: Option<u32>,
    #[serde(default)]
    allow_other: bool,
    #[serde(default)]
    details: String,
    #[serde(default)]
    options: Vec<ApprovalOptionInput>,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

fn default_channel() -> String {
    "general".to_string()
}

pub(super) async fn handle_approval_request(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> Result<Value, BridgeError> {
    let args: ApprovalRequestArgs = parse_args(raw_args)?;
    let project_slug = require_non_empty("project", &args.project)?;
    let channel = require_non_empty("channel", &args.channel)?;
    let title = require_non_empty("title", &args.title)?;
    // Approval gates must name their exact action and target; decision cards may default them
    // (store fills `"decision"` and the channel).
    let (action_kind, target) = match args.kind {
        ApprovalKind::Approval => (
            require_non_empty("action_kind", &args.action_kind)?,
            require_non_empty("target", &args.target)?,
        ),
        ApprovalKind::Decision => (args.action_kind, args.target),
    };
    if action_kind
        .trim()
        .eq_ignore_ascii_case(PINNED_BUDGET_DECISION_ACTION_KIND)
    {
        return Err(BridgeError::Forbidden);
    }

    let session_run_id = if caller.dispatched_run_id.is_some() {
        caller.dispatched_run_id.clone()
    } else if caller.dispatched {
        resolve_active_worktree_runs(state, caller, false)
            .await
            .ok()
            .and_then(|resolved| {
                resolved
                    .single_run_id_for_project(&project_slug)
                    .map(str::to_string)
            })
    } else {
        None
    };

    let created = state
        .store
        .create_approval(CreateApproval {
            project_slug,
            channel,
            requester_id: caller.agent_id.clone(),
            requester_role: Some(caller.role),
            kind: args.kind,
            action_kind,
            title,
            target,
            multi_select: args.multi_select,
            min_selections: args.min_selections,
            max_selections: args.max_selections,
            allow_other: args.allow_other,
            details: args.details,
            options: args.options,
            ttl_secs: args.ttl_secs,
            post_message: true,
            source: caller.message_source(),
            session_run_id,
        })
        .await?;

    Ok(json!({
        "approval": created,
        "message_seq": created.message_seq,
    }))
}

#[derive(Debug, Deserialize)]
struct ApprovalIdArgs {
    approval_id: String,
}

pub(super) async fn handle_approval_get(
    state: &McpState,
    raw_args: Value,
) -> Result<Value, BridgeError> {
    let args: ApprovalIdArgs = parse_args(raw_args)?;
    let id = require_non_empty("approval_id", &args.approval_id)?;
    let approval = state
        .store
        .get_approval(&id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("approval '{id}'")))?;
    Ok(json!({ "approval": approval }))
}

#[derive(Debug, Default, Deserialize)]
struct ApprovalListArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

pub(super) async fn handle_approval_list(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> Result<Value, BridgeError> {
    let args: ApprovalListArgs = parse_args(raw_args)?;
    let parsed_state = args
        .state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ApprovalState::from_str)
        .transpose()?;
    let filter = ApprovalFilter {
        project_slug: args.project,
        channel: args.channel,
        state: parsed_state,
        limit: args.limit,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let approvals = reach::list_approvals(state.store.as_ref(), &reach, filter).await?;
    Ok(json!({ "approvals": approvals }))
}

pub(super) async fn handle_approval_consume(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> Result<Value, BridgeError> {
    let args: ApprovalIdArgs = parse_args(raw_args)?;
    let id = require_non_empty("approval_id", &args.approval_id)?;
    let consumed = state.store.consume_approval(&id, &caller.agent_id).await?;
    Ok(json!({
        "approval": consumed,
        "decision": consumed.decision,
        "decision_note": consumed.decision_note,
    }))
}

pub(super) async fn handle_approval_cancel(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> Result<Value, BridgeError> {
    let args: ApprovalIdArgs = parse_args(raw_args)?;
    let id = require_non_empty("approval_id", &args.approval_id)?;
    let cancelled = state
        .store
        .cancel_approval(&id, &caller.agent_id, caller.role == AgentRole::Admin)
        .await?;
    Ok(json!({ "approval": cancelled }))
}
