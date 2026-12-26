//! REST handlers for first-class approval/decision cards and forum thread following.

use std::str::FromStr;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalRequest, ApprovalState, BridgeError, CreateApproval,
    DecideApproval, MessageSource, PostMessage, ThreadFollow,
};
use bridge_mcp::McpCaller;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{require_admin, require_write};
use crate::error::ApiResult;
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

#[derive(Debug, Default, Deserialize)]
pub struct ListApprovalsQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /api/approvals`
pub async fn list_approvals(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListApprovalsQuery>,
) -> ApiResult<Json<Vec<ApprovalRequest>>> {
    let _caller = extract_caller(caller_ext)?;
    let parsed_state = clean_opt(query.state)
        .map(|s| ApprovalState::from_str(&s))
        .transpose()?;
    let approvals = state
        .store
        .list_approvals(ApprovalFilter {
            project_slug: clean_opt(query.project),
            state: parsed_state,
            limit: query.limit,
        })
        .await?;
    Ok(Json(approvals))
}

#[derive(Debug, Deserialize)]
pub struct CreateApprovalBody {
    #[serde(alias = "project")]
    pub project_slug: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    pub action_kind: String,
    pub title: String,
    pub target: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    #[serde(default = "default_true")]
    pub post_message: bool,
}

fn default_channel() -> String {
    "general".to_string()
}

const fn default_true() -> bool {
    true
}

/// `POST /api/approvals`
pub async fn create_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<CreateApprovalBody>,
) -> ApiResult<Json<ApprovalRequest>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let project_slug = body.project_slug.trim().to_string();
    let channel = body.channel.trim().to_string();
    if project_slug.is_empty() || channel.is_empty() {
        return Err(BridgeError::InvalidInput(
            "project_slug and channel must not be empty".to_string(),
        )
        .into());
    }

    let message_seq = if body.post_message {
        let opts_preview = if body.options.is_empty() {
            "Approve / Reject".to_string()
        } else {
            body.options.join(" / ")
        };
        let mut msg_body = format!(
            "[Approval Requested] **{}**\nAction: `{}` · Target: `{}` · Choices: {opts_preview}",
            body.title.trim(),
            body.action_kind.trim(),
            body.target.trim()
        );
        if !body.details.trim().is_empty() {
            msg_body.push_str("\n\n");
            msg_body.push_str(body.details.trim());
        }
        let posted = state
            .store
            .post_message(PostMessage {
                project_slug: project_slug.clone(),
                channel: channel.clone(),
                author_id: caller.agent_id.clone(),
                author_display: None,
                author_role: Some(caller.role),
                body: msg_body,
                mentions: Vec::new(),
                source: MessageSource::Web,
                external_ref: None,
            })
            .await?;
        Some(posted.seq)
    } else {
        None
    };

    let created = state
        .store
        .create_approval(CreateApproval {
            project_slug,
            channel,
            message_seq,
            requester_id: caller.agent_id,
            action_kind: body.action_kind,
            title: body.title,
            target: body.target,
            details: body.details,
            options: body.options,
            ttl_secs: body.ttl_secs,
        })
        .await?;
    Ok(Json(created))
}

#[derive(Debug, Deserialize)]
pub struct DecideApprovalBody {
    pub decision: String,
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST /api/approvals/{id}/decide` (signed-in `Admin` ONLY)
///
/// Atomically records the operator decision and appends an immutable audit message into the
/// approval's `(project_slug, channel)` mentioning the requester so waiting agents wake immediately.
pub async fn decide_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<DecideApprovalBody>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;

    let decided = state
        .store
        .decide_approval(DecideApproval {
            approval_id: id.trim().to_string(),
            decision: body.decision,
            note: body.note,
            decided_by: caller.agent_id.clone(),
        })
        .await?;

    let mut audit_body = format!(
        "@{} [Approval Decided] **{}** — **{}**\nAction: `{}` · Target: `{}` · Decided by `{}`",
        decided.requester_id,
        decided.title,
        decided
            .decision
            .as_deref()
            .unwrap_or(decided.state.as_str()),
        decided.action_kind,
        decided.target,
        caller.agent_id,
    );
    if let Some(ref note) = decided.decision_note {
        audit_body.push_str("\nNote: ");
        audit_body.push_str(note);
    }

    let audit_msg = state
        .store
        .post_message(PostMessage {
            project_slug: decided.project_slug.clone(),
            channel: decided.channel.clone(),
            author_id: caller.agent_id.clone(),
            author_display: None,
            author_role: Some(caller.role),
            body: audit_body,
            mentions: vec![decided.requester_id.clone()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;

    Ok(Json(json!({
        "approval": decided,
        "audit_message_seq": audit_msg.seq,
    })))
}

/// `POST /api/approvals/{id}/cancel` (requester or admin)
pub async fn cancel_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ApprovalRequest>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let cancelled = state
        .store
        .cancel_approval(id.trim(), &caller.agent_id, caller.role == AgentRole::Admin)
        .await?;
    Ok(Json(cancelled))
}

#[derive(Debug, Deserialize)]
pub struct ThreadFollowBody {
    pub following: bool,
}

/// `POST /api/threads/{id}/follow`
pub async fn set_thread_follow(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<ThreadFollowBody>,
) -> ApiResult<Json<ThreadFollow>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let pref = state
        .store
        .set_thread_follow(id.trim(), &caller.agent_id, body.following)
        .await?;
    Ok(Json(pref))
}
