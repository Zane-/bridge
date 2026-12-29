//! REST handlers for the task file sync.
//!
//! The export command is set through `PATCH /api/dispatch/projects/{slug}` (`task_sync`). These
//! endpoints read how the sync stands, start one and reset the last synced commit, all for the
//! admin only: errors can quote the command's output from the hub machine.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use bridge_core::{BridgeError, TaskSyncStatus};
use bridge_mcp::McpCaller;

use crate::auth::require_admin;
use crate::error::ApiResult;
use crate::routes::extract_caller;
use crate::state::AppState;
use crate::task_sync::{configured, start_sync};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{slug}/task-sync",
            get(get_status).post(sync_now),
        )
        .route("/api/projects/{slug}/task-sync/reset", post(reset))
}

/// The project's slug, once the caller is an admin and the project exists.
async fn admin_project(
    state: &AppState,
    caller_ext: Option<Extension<McpCaller>>,
    slug: &str,
) -> ApiResult<String> {
    require_admin(&extract_caller(caller_ext)?)?;
    let slug = slug.trim().to_ascii_lowercase();
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}' not found")).into());
    }
    Ok(slug)
}

async fn status(state: &AppState, slug: &str) -> ApiResult<TaskSyncStatus> {
    // Read first: a sync that ends in between is then still reported as running.
    let running = state.task_sync.is_running(slug);
    Ok(TaskSyncStatus {
        configured: configured(state, slug).await?.is_some(),
        running,
        state: state.store.get_task_sync_state(slug).await?,
    })
}

/// `GET /api/projects/{slug}/task-sync`
async fn get_status(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<TaskSyncStatus>> {
    let slug = admin_project(&state, caller_ext, &slug).await?;
    Ok(Json(status(&state, &slug).await?))
}

/// `POST /api/projects/{slug}/task-sync` ("Sync now")
async fn sync_now(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<(StatusCode, Json<TaskSyncStatus>)> {
    let slug = admin_project(&state, caller_ext, &slug).await?;
    start_sync(&state, &slug).await?;
    Ok((StatusCode::ACCEPTED, Json(status(&state, &slug).await?)))
}

/// `POST /api/projects/{slug}/task-sync/reset` forgets the last synced commit.
async fn reset(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<TaskSyncStatus>> {
    let slug = admin_project(&state, caller_ext, &slug).await?;
    state.store.reset_task_sync_commit(&slug).await?;
    state.task_sync.forget(&slug);
    Ok(Json(status(&state, &slug).await?))
}
