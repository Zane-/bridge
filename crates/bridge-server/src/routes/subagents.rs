//! REST handlers for cross-model subagents (`/api/subagents/*`).

use axum::extract::{Extension, Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use bridge_core::{AgentRole, BridgeError, SubagentFilter, SubagentTask};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

const DEFAULT_SUBAGENTS_LIMIT: usize = 50;
const MAX_SUBAGENTS_LIMIT: usize = 200;

/// Mounts all `/api/subagents/*` endpoints (owner-only).
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/subagents", get(list_subagents))
        .route("/api/subagents/{id}", get(get_subagent))
        .route("/api/subagents/{id}/cancel", post(cancel_subagent))
}

#[derive(Debug, Default, Deserialize)]
pub struct SubagentListQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub parent_run_id: Option<String>,
    #[serde(default)]
    pub parent_agent_id: Option<String>,
    #[serde(default)]
    pub target_agent_id: Option<String>,
    #[serde(default)]
    pub active_only: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct SubagentListResponse {
    pub subagents: Vec<SubagentTask>,
}

#[derive(Debug, Serialize)]
pub struct SubagentResponse {
    pub subagent: SubagentTask,
}

#[derive(Debug, Default, Deserialize)]
pub struct CancelSubagentRequest {
    #[serde(default)]
    pub reason: Option<String>,
}

fn require_hub_owner(caller: &McpCaller) -> ApiResult<()> {
    if caller.member.is_some() {
        return Err(ApiError(BridgeError::Forbidden));
    }
    Ok(())
}

async fn load_subagent(state: &AppState, id: &str) -> ApiResult<SubagentTask> {
    let trimmed = id.trim();
    state
        .store
        .get_subagent(trimmed)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("subagent '{trimmed}'")))
}

/// `GET /api/subagents?project=&parent_run_id=&parent_agent_id=&target_agent_id=&active_only=&limit=`
pub async fn list_subagents(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<SubagentListQuery>,
) -> ApiResult<Json<SubagentListResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner(&caller)?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_SUBAGENTS_LIMIT)
        .clamp(1, MAX_SUBAGENTS_LIMIT);
    let subagents = state
        .store
        .list_subagents(SubagentFilter {
            project_slug: clean_opt(query.project),
            parent_run_id: clean_opt(query.parent_run_id),
            parent_agent_id: clean_opt(query.parent_agent_id),
            target_agent_id: clean_opt(query.target_agent_id),
            active_only: query.active_only.unwrap_or(false),
            limit: Some(limit),
        })
        .await?;
    Ok(Json(SubagentListResponse { subagents }))
}

/// `GET /api/subagents/{id}`
pub async fn get_subagent(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<SubagentResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner(&caller)?;
    let subagent = load_subagent(&state, &id).await?;
    Ok(Json(SubagentResponse { subagent }))
}

/// `POST /api/subagents/{id}/cancel`
///
/// Cancels a non-terminal subagent task (admin, or the hub owner's parent agent that spawned it).
/// If a child dispatch run has already been claimed, requests cancellation of that run first so the
/// dispatcher terminates the active turn cleanly.
pub async fn cancel_subagent(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    body: Option<Json<CancelSubagentRequest>>,
) -> ApiResult<Json<SubagentResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner(&caller)?;
    require_write(&caller)?;

    let existing = load_subagent(&state, &id).await?;
    let is_parent = existing
        .parent_agent_id
        .trim()
        .eq_ignore_ascii_case(caller.agent_id.trim());
    if caller.role != AgentRole::Admin && !is_parent {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let reason = body.and_then(|Json(payload)| clean_opt(payload.reason));
    let subagent = state
        .store
        .cancel_subagent(&existing.id, &caller.agent_id, reason.as_deref())
        .await?;
    Ok(Json(SubagentResponse { subagent }))
}
