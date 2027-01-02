//! REST handlers for project goals, many-to-many links, and append-only evidence.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post};
use bridge_core::{
    AddGoalLink, CreateGoal, DEFAULT_GOAL_CHECKINS_LIMIT, DEFAULT_GOAL_EVIDENCE_LIMIT, Goal,
    GoalCheckin, GoalCheckinCadence, GoalCheckinStatus, GoalChecklistItem, GoalDirection,
    GoalEvidence, GoalEvidenceSource, GoalFilter, GoalKind, GoalLink, GoalLinkKind, GoalStatus,
    RecordGoalEvidence, UpdateGoal, UpdateGoalAutonomy,
};
use bridge_mcp::{McpCaller, authorize_goal_create, authorize_goal_evidence};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{require_admin, require_write};
use crate::error::{ApiError, ApiResult};
use crate::goal_checkins::{trigger_goal_checkin_now, trigger_goal_checkin_on_activate};
use crate::routes::extract_caller;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{slug}/goals",
            get(list_goals).post(create_goal),
        )
        .route(
            "/api/goals/{id}",
            get(get_goal).patch(update_goal).delete(delete_goal),
        )
        .route("/api/goals/{id}/autonomy", patch(set_goal_autonomy))
        .route(
            "/api/goals/{id}/links",
            get(list_goal_links).post(add_goal_link),
        )
        .route(
            "/api/goals/{id}/links/{kind}/{target_id}",
            delete(remove_goal_link),
        )
        .route(
            "/api/goals/{id}/evidence",
            get(list_goal_evidence).post(record_goal_evidence),
        )
        .route("/api/goals/{id}/checkins", get(list_goal_checkins))
        .route("/api/goals/{id}/checkin", post(run_goal_checkin))
}

#[derive(Debug, Deserialize)]
struct ListGoalsQuery {
    #[serde(default)]
    status: Option<GoalStatus>,
}

/// `GET /api/projects/{slug}/goals`
async fn list_goals(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Query(query): Query<ListGoalsQuery>,
) -> ApiResult<Json<Vec<Goal>>> {
    let _caller = extract_caller(caller_ext)?;
    let goals = state
        .store
        .list_goals(GoalFilter {
            project_slug: slug.trim().to_string(),
            status: query.status,
        })
        .await?;
    Ok(Json(goals))
}

/// `GET /api/goals/{id}`
async fn get_goal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Goal>> {
    let _caller = extract_caller(caller_ext)?;
    let goal = state
        .store
        .get_goal(id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("goal '{id}'")))?;
    Ok(Json(goal))
}

#[derive(Debug, Deserialize)]
struct CreateGoalRequest {
    title: String,
    #[serde(default)]
    statement: String,
    #[serde(default)]
    kind: GoalKind,
    #[serde(default)]
    status: Option<GoalStatus>,
    #[serde(default)]
    metric_name: Option<String>,
    #[serde(default)]
    metric_unit: Option<String>,
    #[serde(default)]
    direction: Option<GoalDirection>,
    #[serde(default)]
    verify_suite: Option<String>,
    #[serde(default)]
    baseline_value: Option<f64>,
    #[serde(default)]
    target_value: Option<f64>,
    #[serde(default)]
    checklist: Vec<GoalChecklistItem>,
    #[serde(default)]
    daily_turn_budget: Option<u32>,
    #[serde(default)]
    checkin_cadence: Option<GoalCheckinCadence>,
    #[serde(default)]
    stop_after_flat_checkins: Option<u32>,
    #[serde(default)]
    thread_id: Option<String>,
}

/// `POST /api/projects/{slug}/goals`
async fn create_goal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<CreateGoalRequest>,
) -> ApiResult<(StatusCode, Json<Goal>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let status = authorize_goal_create(
        caller.role.is_admin(),
        body.status,
        body.kind,
        &body.checklist,
    )?;
    let goal = state
        .store
        .create_goal(CreateGoal {
            project_slug: slug.trim().to_string(),
            title: body.title,
            statement: body.statement,
            kind: body.kind,
            status: Some(status),
            metric_name: body.metric_name,
            metric_unit: body.metric_unit,
            direction: body.direction,
            verify_suite: body.verify_suite,
            baseline_value: body.baseline_value,
            target_value: body.target_value,
            checklist: body.checklist,
            daily_turn_budget: body.daily_turn_budget,
            checkin_cadence: body.checkin_cadence,
            stop_after_flat_checkins: body.stop_after_flat_checkins,
            thread_id: body.thread_id,
            created_by: caller.agent_id.clone(),
        })
        .await?;
    Ok((StatusCode::CREATED, Json(goal)))
}

/// `PATCH /api/goals/{id}`
async fn update_goal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(patch): Json<UpdateGoal>,
) -> ApiResult<Json<Goal>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let prev_status = state
        .store
        .get_goal(id.trim())
        .await?
        .map(|existing| existing.status);
    let goal = state
        .store
        .update_goal(id.trim(), patch, &caller.agent_id, caller.role.is_admin())
        .await?;
    if caller.role.is_admin()
        && prev_status == Some(GoalStatus::Draft)
        && goal.status == GoalStatus::Active
    {
        let kickoff_state = state.clone();
        let kickoff_goal = goal.clone();
        tokio::spawn(async move {
            trigger_goal_checkin_on_activate(&kickoff_state, &kickoff_goal).await;
        });
    }
    Ok(Json(goal))
}

/// `PATCH /api/goals/{id}/autonomy` (admin only). Deliberately not part of `UpdateGoal`, which
/// agents can reach over MCP.
async fn set_goal_autonomy(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateGoalAutonomy>,
) -> ApiResult<Json<Goal>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let goal = state.store.set_goal_autonomy(id.trim(), body).await?;
    Ok(Json(goal))
}

/// `DELETE /api/goals/{id}` (admin only).
async fn delete_goal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let project_slug = state.store.delete_goal(id.trim()).await?;
    Ok(Json(json!({
        "deleted": true,
        "goal_id": id.trim(),
        "project_slug": project_slug,
    })))
}

/// `GET /api/goals/{id}/links`
async fn list_goal_links(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<GoalLink>>> {
    let _caller = extract_caller(caller_ext)?;
    let exists = state.store.get_goal(id.trim()).await?;
    if exists.is_none() {
        return Err(ApiError::not_found(format!("goal '{id}'")));
    }
    Ok(Json(state.store.list_goal_links(id.trim()).await?))
}

#[derive(Debug, Deserialize)]
struct AddGoalLinkRequest {
    target_kind: GoalLinkKind,
    target_id: String,
}

/// `POST /api/goals/{id}/links`
async fn add_goal_link(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<AddGoalLinkRequest>,
) -> ApiResult<(StatusCode, Json<GoalLink>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let link = state
        .store
        .add_goal_link(AddGoalLink {
            goal_id: id.trim().to_string(),
            target_kind: body.target_kind,
            target_id: body.target_id,
            checklist_item_id: None,
            created_by: caller.agent_id.clone(),
        })
        .await?;
    Ok((StatusCode::CREATED, Json(link)))
}

/// `DELETE /api/goals/{id}/links/{kind}/{target_id}`
async fn remove_goal_link(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((id, kind_raw, target_id)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let target_kind = kind_raw.parse::<GoalLinkKind>()?;
    let (_, removed) = state
        .store
        .remove_goal_link(id.trim(), target_kind, target_id.trim())
        .await?;
    Ok(Json(json!({
        "goal_id": id.trim(),
        "target_kind": target_kind,
        "target_id": target_id.trim(),
        "removed": removed,
    })))
}

#[derive(Debug, Deserialize)]
struct ListEvidenceQuery {
    #[serde(default)]
    source: Option<GoalEvidenceSource>,
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/goals/{id}/evidence`
async fn list_goal_evidence(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<ListEvidenceQuery>,
) -> ApiResult<Json<Vec<GoalEvidence>>> {
    let _caller = extract_caller(caller_ext)?;
    let exists = state.store.get_goal(id.trim()).await?;
    if exists.is_none() {
        return Err(ApiError::not_found(format!("goal '{id}'")));
    }
    let rows = state
        .store
        .list_goal_evidence(
            id.trim(),
            query.source,
            query.limit.unwrap_or(DEFAULT_GOAL_EVIDENCE_LIMIT),
        )
        .await?;
    Ok(Json(rows))
}

#[derive(Debug, Deserialize)]
struct RecordEvidenceRequest {
    source: GoalEvidenceSource,
    #[serde(default)]
    value: Option<f64>,
    #[serde(default)]
    verification_run_id: Option<String>,
    #[serde(default)]
    commit_sha: Option<String>,
    #[serde(default)]
    attachment_id: Option<String>,
    #[serde(default)]
    summary: String,
}

/// `POST /api/goals/{id}/evidence`
async fn record_goal_evidence(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<RecordEvidenceRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    authorize_goal_evidence(caller.role.is_admin(), body.source)?;
    let (evidence, goal) = state
        .store
        .record_goal_evidence(RecordGoalEvidence {
            goal_id: id.trim().to_string(),
            source: body.source,
            value: body.value,
            verification_run_id: body.verification_run_id,
            commit_sha: body.commit_sha,
            attachment_id: body.attachment_id,
            summary: body.summary,
            recorded_by: caller.agent_id.clone(),
        })
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "evidence": evidence, "goal": goal })),
    ))
}

#[derive(Debug, Deserialize)]
struct ListCheckinsQuery {
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/goals/{id}/checkins`
async fn list_goal_checkins(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<ListCheckinsQuery>,
) -> ApiResult<Json<Vec<GoalCheckin>>> {
    let _caller = extract_caller(caller_ext)?;
    let exists = state.store.get_goal(id.trim()).await?;
    if exists.is_none() {
        return Err(ApiError::not_found(format!("goal '{id}'")));
    }
    let rows = state
        .store
        .list_goal_checkins(
            id.trim(),
            query.limit.unwrap_or(DEFAULT_GOAL_CHECKINS_LIMIT),
        )
        .await?;
    Ok(Json(rows))
}

/// `POST /api/goals/{id}/checkin` (admin only).
async fn run_goal_checkin(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let (checkin, goal) = trigger_goal_checkin_now(&state, id.trim(), &caller.agent_id).await?;
    let status = if checkin.status == GoalCheckinStatus::AwaitingMeasurement {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(json!({ "checkin": checkin, "goal": goal }))))
}
