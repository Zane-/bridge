//! REST handlers for hub verification runs (`bridge_verify`).
//!
//! Suites themselves are configured by admins via `PATCH /api/dispatch/projects/{slug}` settings
//! (`verify_suites`); these endpoints only start and read runs.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use bridge_core::{VerificationFilter, VerificationRun};
use bridge_mcp::{McpCaller, VerifyRequest, start_verifications};
use serde_json::Value;

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/verifications",
            get(list_verifications).post(create_verifications),
        )
        .route("/api/verifications/{id}", get(get_verification))
}

/// `GET /api/verifications?project_slug=&sha=&suite=&limit=`
async fn list_verifications(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(filter): Query<VerificationFilter>,
) -> ApiResult<Json<Vec<VerificationRun>>> {
    let _caller = extract_caller(caller_ext)?;
    Ok(Json(state.store.list_verification_runs(filter).await?))
}

/// `GET /api/verifications/{id}`
async fn get_verification(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<VerificationRun>> {
    let _caller = extract_caller(caller_ext)?;
    let run = state
        .store
        .get_verification_run(id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("verification run '{id}'")))?;
    Ok(Json(run))
}

/// `POST /api/verifications` with `{project_slug, sha, suites?, force?}`.
async fn create_verifications(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<VerifyRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let mcp = state.mcp_state();
    let started = start_verifications(&mcp, &caller.agent_id, body).await?;
    Ok((StatusCode::ACCEPTED, Json(started)))
}
