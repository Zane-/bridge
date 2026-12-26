//! MCP tool handlers for first-class approval/decision requests.
//!
//! Agents may request, inspect by ID, list, consume (one-time after approval), and cancel their
//! own pending approvals; deciding requires a signed-in human `Admin` session via REST
//! (`POST /api/approvals/{id}/decide`).

use std::str::FromStr;

use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalOptionInput, ApprovalState, BridgeError, CreateApproval,
    MessageSource,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty};

#[derive(Debug, Deserialize)]
struct ApprovalRequestArgs {
    #[serde(alias = "project_slug")]
    project: String,
    #[serde(default = "default_channel")]
    channel: String,
    action_kind: String,
    title: String,
    target: String,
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
    let action_kind = require_non_empty("action_kind", &args.action_kind)?;
    let title = require_non_empty("title", &args.title)?;
    let target = require_non_empty("target", &args.target)?;

    let created = state
        .store
        .create_approval(CreateApproval {
            project_slug,
            channel,
            requester_id: caller.agent_id.clone(),
            requester_role: Some(caller.role),
            action_kind,
            title,
            target,
            details: args.details,
            options: args.options,
            ttl_secs: args.ttl_secs,
            post_message: true,
            source: MessageSource::Mcp,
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
    state: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

pub(super) async fn handle_approval_list(
    state: &McpState,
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
    let approvals = state
        .store
        .list_approvals(ApprovalFilter {
            project_slug: args.project,
            state: parsed_state,
            limit: args.limit,
        })
        .await?;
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
