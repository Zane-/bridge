//! REST handlers for the Hub build-lease priority queue (`/api/leases/*`).

use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use bridge_core::{
    AcquireBuildLeaseRequest, AcquireBuildLeaseResponse, BridgeError, BuildLeaseSnapshot,
};
use bridge_mcp::McpCaller;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::require_write;
use crate::build_lease::{DEFAULT_TURN_TOKEN_TTL_SECS, TurnLeaseToken, WaitLeaseOutcome};
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;

const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 25;
const MIN_WAIT_TIMEOUT_SECS: u64 = 1;
const MAX_WAIT_TIMEOUT_SECS: u64 = 30;

/// Mounts all `/api/leases/*` endpoints.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/leases", get(get_leases))
        .route("/api/leases/acquire", post(acquire_lease))
        .route("/api/leases/turn-token", post(create_turn_token))
        .route("/api/leases/{id}/wait", get(wait_lease))
        .route("/api/leases/{id}/heartbeat", post(heartbeat_lease))
        .route("/api/leases/{id}", delete(release_lease))
}

/// `GET /api/leases`
async fn get_leases(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<BuildLeaseSnapshot>> {
    let _caller = extract_caller(caller_ext)?;
    Ok(Json(state.build_leases.snapshot()))
}

fn enforce_turn_token_ownership(
    state: &AppState,
    turn_token_ext: Option<&Extension<TurnLeaseToken>>,
    lease_id: &str,
) -> Result<(), ApiError> {
    let Some(Extension(grant)) = turn_token_ext else {
        return Ok(());
    };
    if !state
        .build_leases
        .check_turn_token_lease_ownership(grant, lease_id)
    {
        return Err(ApiError(BridgeError::Forbidden));
    }
    Ok(())
}

/// `POST /api/leases/acquire`
async fn acquire_lease(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    turn_token_ext: Option<Extension<TurnLeaseToken>>,
    Json(mut req): Json<AcquireBuildLeaseRequest>,
) -> ApiResult<Json<AcquireBuildLeaseResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    if let Some(Extension(grant)) = turn_token_ext {
        req.project_slug = grant.project_slug;
        req.holder = grant.agent_id;
        req.priority = None;
    } else {
        if req.project_slug.trim().is_empty() {
            req.project_slug = "external".to_string();
        }
        if req.holder.trim().is_empty() {
            req.holder = caller.agent_id;
        }
    }
    if req.label.trim().is_empty() {
        req.label = "build".to_string();
    }
    if req.priority.is_none() {
        let resolved = state
            .effective_project_build_priority(&req.project_slug)
            .await;
        req.priority = Some(resolved);
    }

    Ok(Json(state.build_leases.request(req)))
}

#[derive(Debug, Default, Deserialize)]
struct WaitLeaseQuery {
    #[serde(default)]
    timeout_secs: Option<u64>,
}

/// `GET /api/leases/{id}/wait?timeout_secs=25`
async fn wait_lease(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    turn_token_ext: Option<Extension<TurnLeaseToken>>,
    Path(id): Path<String>,
    Query(query): Query<WaitLeaseQuery>,
) -> ApiResult<Response> {
    let _caller = extract_caller(caller_ext)?;
    let lease_id = id.trim();
    enforce_turn_token_ownership(&state, turn_token_ext.as_ref(), lease_id)?;
    let timeout_secs = query
        .timeout_secs
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_SECS)
        .clamp(MIN_WAIT_TIMEOUT_SECS, MAX_WAIT_TIMEOUT_SECS);
    match state
        .build_leases
        .wait_for_lease(lease_id, Duration::from_secs(timeout_secs))
        .await
    {
        WaitLeaseOutcome::State(resp) => Ok((StatusCode::OK, Json(resp)).into_response()),
        WaitLeaseOutcome::Cancelled => Ok((
            StatusCode::GONE,
            Json(json!({
                "error": "build lease was cancelled",
                "code": "gone",
            })),
        )
            .into_response()),
        WaitLeaseOutcome::NotFound => Err(ApiError::not_found(format!("build lease '{lease_id}'"))),
    }
}

#[derive(Debug, Default, Deserialize)]
struct HeartbeatLeaseRequest {
    #[serde(default)]
    ttl_secs: Option<u64>,
}

/// `POST /api/leases/{id}/heartbeat`
async fn heartbeat_lease(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    turn_token_ext: Option<Extension<TurnLeaseToken>>,
    Path(id): Path<String>,
    body: Option<Json<HeartbeatLeaseRequest>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let lease_id = id.trim();
    enforce_turn_token_ownership(&state, turn_token_ext.as_ref(), lease_id)?;
    let ttl_secs = body.and_then(|Json(payload)| payload.ttl_secs);
    let lease = state
        .build_leases
        .heartbeat(lease_id, ttl_secs)
        .ok_or_else(|| ApiError::not_found(format!("active build lease '{lease_id}'")))?;
    Ok(Json(json!({ "lease": lease })))
}

/// `DELETE /api/leases/{id}`
async fn release_lease(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    turn_token_ext: Option<Extension<TurnLeaseToken>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let lease_id = id.trim();
    enforce_turn_token_ownership(&state, turn_token_ext.as_ref(), lease_id)?;
    let (released, snapshot) = state.build_leases.release(lease_id);
    Ok(Json(json!({
        "released": released,
        "snapshot": snapshot,
    })))
}

#[derive(Debug, Deserialize)]
struct CreateTurnTokenRequest {
    project_slug: String,
    agent_id: String,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

/// `POST /api/leases/turn-token`
async fn create_turn_token(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<CreateTurnTokenRequest>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let project_slug = body.project_slug.trim();
    if project_slug.is_empty() {
        return Err(ApiError::bad_request("project_slug must not be empty"));
    }
    let agent_id = body.agent_id.trim();
    if agent_id.is_empty() {
        return Err(ApiError::bad_request("agent_id must not be empty"));
    }
    if !caller.role.is_admin() && !agent_id.eq_ignore_ascii_case(&caller.agent_id) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let ttl_secs = body.ttl_secs.unwrap_or(DEFAULT_TURN_TOKEN_TTL_SECS);
    let (token, expires_at) = state
        .build_leases
        .issue_turn_token(project_slug, agent_id, ttl_secs);
    Ok(Json(json!({
        "token": token,
        "expires_at": expires_at,
    })))
}
