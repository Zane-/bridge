//! REST handlers for roadmap milestones.
//!
//! Items are scheduled under a milestone through the normal item endpoints
//! (`PATCH /api/items/{id}` with `milestone_id` / `clear_milestone`).

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch};
use bridge_core::{BridgeError, CreateMilestone, Milestone, MilestoneStatus, UpdateMilestone};
use bridge_mcp::McpCaller;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{require_admin, require_write};
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{slug}/milestones",
            get(list_milestones).post(create_milestone),
        )
        .route(
            "/api/milestones/{id}",
            patch(update_milestone)
                .get(get_milestone)
                .delete(delete_milestone),
        )
}

/// `GET /api/projects/{slug}/milestones`
async fn list_milestones(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<Vec<Milestone>>> {
    let _caller = extract_caller(caller_ext)?;
    Ok(Json(state.store.list_milestones(slug.trim()).await?))
}

/// `GET /api/milestones/{id}`
async fn get_milestone(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Milestone>> {
    let _caller = extract_caller(caller_ext)?;
    let milestone = state
        .store
        .get_milestone(id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("milestone '{id}'")))?;
    Ok(Json(milestone))
}

#[derive(Debug, Deserialize)]
struct CreateMilestoneRequest {
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    status: Option<MilestoneStatus>,
    #[serde(default)]
    target_date: Option<String>,
    #[serde(default)]
    sort_order: Option<i64>,
    #[serde(default)]
    auto_drive: bool,
}

const fn is_hub_owner_admin(caller: &McpCaller) -> bool {
    caller.role.is_admin() && caller.member.is_none()
}

/// `POST /api/projects/{slug}/milestones`
async fn create_milestone(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<CreateMilestoneRequest>,
) -> ApiResult<(StatusCode, Json<Milestone>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if body.auto_drive && !is_hub_owner_admin(&caller) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let milestone = state
        .store
        .create_milestone(CreateMilestone {
            project_slug: slug.trim().to_string(),
            title: body.title,
            description: body.description,
            status: body.status,
            target_date: body.target_date,
            sort_order: body.sort_order,
            auto_drive: body.auto_drive,
            created_by: caller.agent_id.clone(),
        })
        .await?;
    if milestone.auto_drive && milestone.status == MilestoneStatus::Active {
        state.work_queue_wake.notify_one();
    }
    Ok((StatusCode::CREATED, Json(milestone)))
}

/// `PATCH /api/milestones/{id}`
async fn update_milestone(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(patch): Json<UpdateMilestone>,
) -> ApiResult<Json<Milestone>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if patch.auto_drive.is_some() && !is_hub_owner_admin(&caller) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let updated = state.store.update_milestone(id.trim(), patch).await?;
    if updated.auto_drive && updated.status == MilestoneStatus::Active {
        state.work_queue_wake.notify_one();
    }
    Ok(Json(updated))
}

/// `DELETE /api/milestones/{id}` (admin only). Items are unscheduled, never deleted.
async fn delete_milestone(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let unscheduled = state.store.delete_milestone(id.trim()).await?;
    Ok(Json(json!({
        "deleted": true,
        "milestone_id": id.trim(),
        "unscheduled_items": unscheduled,
    })))
}
