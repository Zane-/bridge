//! REST handlers for first-class approval/decision cards and forum thread following.

use std::str::FromStr;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::HeaderMap;
use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalKind, ApprovalOptionInput, ApprovalRequest, ApprovalState,
    BridgeError, CreateApproval, DecideApproval, MemberRole, MessageSource, ThreadFollow,
};
use bridge_mcp::{McpCaller, reach};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{require_admin, require_write};
use crate::error::ApiResult;
use crate::routes::me::require_signed_in;
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

#[derive(Debug, Default, Deserialize)]
pub struct ListApprovalsQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    /// Optional channel/thread filter (`general`, `thread:<id>`, `item:<id>`, ...).
    #[serde(default)]
    pub channel: Option<String>,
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
    let caller = extract_caller(caller_ext)?;
    let parsed_state = clean_opt(query.state)
        .map(|s| ApprovalState::from_str(&s))
        .transpose()?;
    let filter = ApprovalFilter {
        project_slug: clean_opt(query.project),
        channel: clean_opt(query.channel),
        state: parsed_state,
        limit: query.limit,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let approvals = reach::list_approvals(state.store.as_ref(), &reach, filter).await?;
    Ok(Json(approvals))
}

/// `GET /api/approvals/{id}` — canonical lookup by approval ID.
pub async fn get_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ApprovalRequest>> {
    let _caller = extract_caller(caller_ext)?;
    let approval = state
        .store
        .get_approval(id.trim())
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("approval '{}'", id.trim())))?;
    Ok(Json(approval))
}

#[derive(Debug, Deserialize)]
pub struct CreateApprovalBody {
    #[serde(alias = "project")]
    pub project_slug: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    #[serde(default)]
    pub kind: ApprovalKind,
    #[serde(default)]
    pub action_kind: String,
    pub title: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default)]
    pub min_selections: Option<u32>,
    #[serde(default)]
    pub max_selections: Option<u32>,
    #[serde(default)]
    pub allow_other: bool,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub options: Vec<ApprovalOptionInput>,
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

    let created = state
        .store
        .create_approval(CreateApproval {
            project_slug: body.project_slug,
            channel: body.channel,
            requester_id: caller.agent_id,
            requester_role: Some(caller.role),
            kind: body.kind,
            action_kind: body.action_kind,
            title: body.title,
            target: body.target,
            multi_select: body.multi_select,
            min_selections: body.min_selections,
            max_selections: body.max_selections,
            allow_other: body.allow_other,
            details: body.details,
            options: body.options,
            ttl_secs: body.ttl_secs,
            post_message: body.post_message,
            source: if caller.dispatched {
                MessageSource::Dispatched
            } else {
                MessageSource::Web
            },
            session_run_id: caller.dispatched_run_id.clone(),
        })
        .await?;
    Ok(Json(created))
}

#[derive(Debug, Deserialize)]
pub struct DecideApprovalBody {
    /// Single chosen label (approval cards, or single-pick decision cards).
    #[serde(default)]
    pub decision: String,
    /// Decision cards: every picked option label.
    #[serde(default)]
    pub selected_options: Vec<String>,
    /// Decision cards with `allow_other`: free-form answer. `decision_text` (the response field
    /// name) is accepted as an alias so clients can echo the stored shape.
    #[serde(default, alias = "decision_text")]
    pub other_text: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST /api/approvals/{id}/decide`: the hub owner, or a signed-in member who is Admin on the
/// card's project (see [`bridge_core::BridgeStore::list_member_approval_projects`]).
///
/// Atomically records the operator decision AND appends the immutable audit message inside the
/// same database transaction.
pub async fn decide_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<DecideApprovalBody>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    if caller.member.is_some() {
        require_signed_in(&state, &caller, &headers).await?;
    } else {
        require_admin(&caller)?;
    }

    let (decided, audit_msg) = state
        .store
        .decide_approval(DecideApproval {
            approval_id: id.trim().to_string(),
            decision: body.decision,
            selected_options: body.selected_options,
            other_text: body.other_text,
            note: body.note,
            decided_by: caller.agent_id,
            decided_by_role: Some(caller.role),
            source: MessageSource::Web,
        })
        .await?;

    Ok(Json(json!({
        "approval": decided,
        "audit_message_seq": audit_msg.seq,
    })))
}

/// `POST /api/approvals/{id}/consume` — atomically marks an approved card as used (one-time).
pub async fn consume_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ApprovalRequest>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let consumed = state
        .store
        .consume_approval(id.trim(), &caller.agent_id)
        .await?;
    Ok(Json(consumed))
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
