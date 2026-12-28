//! REST handlers for Project Autopilots (`0d9b23ef`).
//!
//! - `GET /api/autopilots?project=` — list rules (any authenticated caller)
//! - `POST /api/autopilots` — create a rule (admin only)
//! - `PATCH /api/autopilots/{id}` — update / toggle a rule (admin only)
//! - `DELETE /api/autopilots/{id}` — delete a rule (admin only)
//! - `POST /api/autopilots/{id}/run` — manually test-fire a rule (admin only)
//! - `GET /api/autopilots/{id}/runs?limit=` — list recent audit runs (any authenticated caller)

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use bridge_core::{
    AutopilotRule, AutopilotRun, BridgeError, CreateAutopilotRule, MemberRole, UpdateAutopilotRule,
};
use bridge_mcp::McpCaller;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::require_admin;
use crate::autopilots::trigger_rule_manually;
use crate::error::{ApiError, ApiResult};
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/autopilots",
            get(list_autopilots).post(create_autopilot),
        )
        .route(
            "/api/autopilots/{id}",
            patch(update_autopilot).delete(delete_autopilot),
        )
        .route("/api/autopilots/{id}/run", post(run_autopilot_now))
        .route("/api/autopilots/{id}/runs", get(list_autopilot_runs))
}

#[derive(Debug, Default, Deserialize)]
struct ListAutopilotsQuery {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ListRunsQuery {
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_autopilots(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListAutopilotsQuery>,
) -> ApiResult<Json<Vec<AutopilotRule>>> {
    let caller = extract_caller(caller_ext)?;
    let project = clean_opt(query.project);
    let mut rules = state.store.list_autopilot_rules(project.as_deref()).await?;
    caller
        .reach(MemberRole::Viewer)
        .retain(&mut rules, |rule| &rule.project_slug);
    Ok(Json(rules))
}

async fn create_autopilot(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(mut body): Json<CreateAutopilotRule>,
) -> ApiResult<(StatusCode, Json<AutopilotRule>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = body.project_slug.trim().to_ascii_lowercase();
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}' not found")).into());
    }
    body.project_slug = slug;
    body.created_by = caller.agent_id;
    let created = state.store.create_autopilot_rule(body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_autopilot(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateAutopilotRule>,
) -> ApiResult<Json<AutopilotRule>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let updated = state.store.update_autopilot_rule(id.trim(), body).await?;
    Ok(Json(updated))
}

async fn delete_autopilot(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let clean_id = id.trim().to_string();
    let project_slug = state.store.delete_autopilot_rule(&clean_id).await?;
    Ok(Json(json!({
        "deleted": true,
        "rule_id": clean_id,
        "project_slug": project_slug,
    })))
}

#[derive(Debug, Default, Deserialize)]
struct RunAutopilotBody {
    #[serde(default)]
    item_id: Option<String>,
}

async fn run_autopilot_now(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    body: Option<Json<RunAutopilotBody>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let explicit_item = body.and_then(|Json(b)| clean_opt(b.item_id));
    let (run, rule) = trigger_rule_manually(
        &state,
        id.trim(),
        &caller.agent_id,
        explicit_item.as_deref(),
    )
    .await?;
    Ok(Json(json!({
        "run": run,
        "rule": rule,
    })))
}

async fn list_autopilot_runs(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<ListRunsQuery>,
) -> ApiResult<Json<Vec<AutopilotRun>>> {
    let _caller = extract_caller(caller_ext)?;
    if state.store.get_autopilot_rule(id.trim()).await?.is_none() {
        return Err(ApiError::not_found(format!("autopilot rule '{id}'")));
    }
    let runs = state
        .store
        .list_autopilot_runs(id.trim(), query.limit.unwrap_or(25))
        .await?;
    Ok(Json(runs))
}
