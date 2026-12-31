//! REST handlers for Project Autopilots (`0d9b23ef`).
//!
//! - `GET /api/autopilots?project=` — list rules (any authenticated caller)
//! - `GET /api/autopilots/recipes?project=` — language-tailored deterministic recipe catalog
//! - `POST /api/autopilots/onboard` — idempotently onboard recommended autopilots for a project (admin only)
//! - `POST /api/autopilots` — create a rule (admin only)
//! - `PATCH /api/autopilots/{id}` — update / toggle a rule (admin only)
//! - `DELETE /api/autopilots/{id}` — delete a rule (admin only)
//! - `POST /api/autopilots/{id}/run` — manually test-fire a rule (admin only)
//! - `GET /api/autopilots/{id}/runs?limit=` — list recent audit runs (any authenticated caller)

use std::collections::BTreeSet;
use std::path::Path;

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use bridge_core::{
    AutopilotRecipeCatalog, AutopilotRecipeCategory, AutopilotRule, AutopilotRun, BridgeError,
    BridgeResult, CreateAutopilotRule, MemberRole, OnboardAutopilotsRequest,
    OnboardAutopilotsResponse, UpdateAutopilotRule, recommended_autopilot_recipes,
};
use bridge_mcp::McpCaller;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::require_admin;
use crate::autopilot_maintenance::resolve_project_repo_and_toolchains;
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
        .route("/api/autopilots/recipes", get(list_autopilot_recipes))
        .route("/api/autopilots/onboard", post(onboard_autopilots))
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

async fn list_autopilot_recipes(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListAutopilotsQuery>,
) -> ApiResult<Json<AutopilotRecipeCatalog>> {
    let caller = extract_caller(caller_ext)?;
    let slug = clean_opt(query.project)
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| BridgeError::InvalidInput("query parameter 'project' is required".into()))?;
    if !caller.reach(MemberRole::Viewer).includes(&slug) {
        return Err(BridgeError::Forbidden.into());
    }
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}' not found")).into());
    }
    let (_, toolchains) = resolve_project_repo_and_toolchains(&state, &slug, None).await;
    let recipes = recommended_autopilot_recipes(&toolchains);
    Ok(Json(AutopilotRecipeCatalog {
        project_slug: slug,
        toolchains,
        recipes,
    }))
}

async fn onboard_autopilots(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<OnboardAutopilotsRequest>,
) -> ApiResult<Json<OnboardAutopilotsResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = body.project_slug.trim().to_ascii_lowercase();
    if slug.is_empty() {
        return Err(BridgeError::InvalidInput("project_slug is required".into()).into());
    }
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}' not found")).into());
    }
    let resp = onboard_project_autopilots(
        &state,
        &slug,
        &caller.agent_id,
        None,
        body.recipe_keys.as_deref(),
        body.include_workflow_defaults,
    )
    .await?;
    Ok(Json(resp))
}

/// Idempotently installs recommended language-aware deterministic autopilot rules for `project_slug`.
pub(crate) async fn onboard_project_autopilots(
    state: &AppState,
    project_slug: &str,
    created_by: &str,
    explicit_cwd: Option<&Path>,
    recipe_keys: Option<&[String]>,
    include_workflow_defaults: bool,
) -> BridgeResult<OnboardAutopilotsResponse> {
    let (_, toolchains) =
        resolve_project_repo_and_toolchains(state, project_slug, explicit_cwd).await;
    let catalog = recommended_autopilot_recipes(&toolchains);
    let requested_keys: Option<BTreeSet<String>> = recipe_keys
        .filter(|keys| !keys.is_empty())
        .map(|keys| keys.iter().map(|k| k.trim().to_ascii_lowercase()).collect());

    if let Some(ref keys) = requested_keys {
        let known: BTreeSet<String> = catalog.iter().map(|r| r.key.to_ascii_lowercase()).collect();
        for key in keys {
            if !known.contains(key) {
                return Err(BridgeError::InvalidInput(format!(
                    "unknown or inapplicable autopilot recipe '{key}' for project '{project_slug}'"
                )));
            }
        }
    }

    let existing_names: BTreeSet<String> = state
        .store
        .list_autopilot_rules(Some(project_slug))
        .await?
        .into_iter()
        .map(|r| r.name.trim().to_ascii_lowercase())
        .collect();

    let mut created = Vec::new();
    let mut skipped_existing = Vec::new();

    for recipe in catalog {
        let selected = match &requested_keys {
            Some(keys) => keys.contains(&recipe.key.to_ascii_lowercase()),
            None => {
                recipe.recommended_for_onboarding
                    || (include_workflow_defaults
                        && recipe.category == AutopilotRecipeCategory::Workflow
                        && recipe.key != "auto-merge-ci-green")
            }
        };
        if !selected {
            continue;
        }
        let lower_name = recipe.spec.name.trim().to_ascii_lowercase();
        if existing_names.contains(&lower_name) {
            skipped_existing.push(recipe.spec.name);
            continue;
        }
        let rule = state
            .store
            .create_autopilot_rule(recipe.spec.into_create_rule(project_slug, created_by))
            .await?;
        created.push(rule);
    }

    Ok(OnboardAutopilotsResponse {
        project_slug: project_slug.to_string(),
        toolchains,
        created,
        skipped_existing,
    })
}

async fn update_autopilot(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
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
    AxumPath(id): AxumPath<String>,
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
    AxumPath(id): AxumPath<String>,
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
    AxumPath(id): AxumPath<String>,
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
