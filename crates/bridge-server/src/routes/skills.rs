//! REST handlers for Project Skills and Hub-global skills (`SKILL.md` v2).
//!
//! - `GET /api/projects/{slug}/skills` — every skill in effect for the project (admin DB skills,
//!   default-branch `.bridge/skills/**/SKILL.md`, and Hub-global skills) with per-project
//!   overrides applied.
//! - `POST /api/projects/{slug}/skills` — create an admin-managed project skill (admin only).
//! - `GET /api/skills/global` — list Hub-global default skills (any authenticated caller).
//! - `POST /api/skills/global` — create a Hub-global default skill (admin only).
//! - `PATCH /api/skills/{id}` / `DELETE /api/skills/{id}` — update or delete an admin-managed
//!   project or Hub-global skill (admin only).
//! - `PATCH /api/projects/{slug}/skills/{skill_id}/override` — per-project enable/disable of a
//!   Hub-global or repo skill (admin only).
//! - `POST /api/projects/{slug}/skills/test-triggers` — Live Skill Trigger Tester.
//! - `POST /api/projects/{slug}/skills/reindex` — re-embed skill intent vectors (admin only).
//!
//! Every mutation notifies [`crate::skill_engine::SkillEngine::on_skill_mutated`] so the
//! dedicated skill vector cache never serves stale intents.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use bridge_core::{
    CreateProjectSkill, HUB_GLOBAL_SKILL_SCOPE, ProjectSkill, ProjectSkillOverride,
    ProjectSkillsResponse, SkillSource, SkillTriggerTestRequest, SkillTriggerTestResponse,
    UpdateProjectSkill, UpsertProjectSkillOverride,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::skill_engine::SkillReindexSummary;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{slug}/skills",
            get(list_project_skills).post(create_project_skill),
        )
        .route(
            "/api/skills/global",
            get(list_global_skills).post(create_global_skill),
        )
        .route(
            "/api/skills/{id}",
            patch(update_project_skill).delete(delete_project_skill),
        )
        .route(
            "/api/projects/{slug}/skills/{skill_id}/override",
            patch(override_project_skill),
        )
        .route(
            "/api/projects/{slug}/skills/test-triggers",
            post(test_skill_triggers),
        )
        .route(
            "/api/projects/{slug}/skills/reindex",
            post(reindex_project_skills),
        )
}

/// Response for `GET /api/skills/global`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalSkillsResponse {
    /// Hub-global default skills.
    pub skills: Vec<ProjectSkill>,
}

/// Body for `PATCH /api/projects/{slug}/skills/{skill_id}/override`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSkillOverrideBody {
    /// Whether the skill is enabled for this project.
    pub enabled: bool,
}

fn clean_project_slug(raw: &str) -> ApiResult<String> {
    let slug = raw.trim().to_ascii_lowercase();
    if slug.is_empty() || slug == HUB_GLOBAL_SKILL_SCOPE {
        return Err(ApiError::not_found(format!("project '{slug}'")));
    }
    Ok(slug)
}

async fn require_project(state: &AppState, raw_slug: &str) -> ApiResult<String> {
    let slug = clean_project_slug(raw_slug)?;
    if state.store.get_project(&slug).await?.is_none() {
        return Err(ApiError::not_found(format!("project '{slug}'")));
    }
    Ok(slug)
}

/// Mutation scope for a stored skill: `None` for Hub-global skills, else the owning project.
fn mutation_scope(skill: &ProjectSkill) -> Option<String> {
    (skill.source != SkillSource::HubGlobal && skill.project_slug != HUB_GLOBAL_SKILL_SCOPE)
        .then(|| skill.project_slug.clone())
}

async fn list_project_skills(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<ProjectSkillsResponse>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = require_project(&state, &slug).await?;
    // Refreshing runs `git fetch` with the hub owner's credentials.
    let refresh = caller.member.is_none() && caller.held_to.is_none();
    let effective = state
        .skill_engine
        .load_effective_skills(&clean_slug, refresh)
        .await?;
    Ok(Json(ProjectSkillsResponse {
        project_slug: effective.project_slug,
        default_branch: effective.default_branch,
        repo_ref: effective.repo_ref,
        repo_commit_sha: effective.repo_commit_sha,
        repo_error: effective.repo_error,
        warnings: effective.warnings,
        skills: effective.skills,
    }))
}

async fn create_project_skill(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(mut body): Json<CreateProjectSkill>,
) -> ApiResult<(StatusCode, Json<ProjectSkill>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let clean_slug = require_project(&state, &slug).await?;
    body.project_slug.clone_from(&clean_slug);
    body.created_by = caller.agent_id;
    let created = state.store.create_project_skill(body).await?;
    state.skill_engine.on_skill_mutated(Some(&clean_slug));
    Ok((StatusCode::CREATED, Json(created)))
}

async fn list_global_skills(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<GlobalSkillsResponse>> {
    let _caller = extract_caller(caller_ext)?;
    let skills = state.store.list_global_skills().await?;
    Ok(Json(GlobalSkillsResponse { skills }))
}

async fn create_global_skill(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(mut body): Json<CreateProjectSkill>,
) -> ApiResult<(StatusCode, Json<ProjectSkill>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    body.project_slug = HUB_GLOBAL_SKILL_SCOPE.to_string();
    body.created_by = caller.agent_id;
    let created = state.store.create_global_skill(body).await?;
    state.skill_engine.on_skill_mutated(None);
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_project_skill(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateProjectSkill>,
) -> ApiResult<Json<ProjectSkill>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let updated = state.store.update_project_skill(id.trim(), body).await?;
    state
        .skill_engine
        .on_skill_mutated(mutation_scope(&updated).as_deref());
    Ok(Json(updated))
}

async fn delete_project_skill(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let clean_id = id.trim().to_string();
    let project_slug = state.store.delete_project_skill(&clean_id).await?;
    let scope = (project_slug != HUB_GLOBAL_SKILL_SCOPE).then_some(project_slug.as_str());
    state.skill_engine.on_skill_mutated(scope);
    Ok(Json(json!({
        "deleted": true,
        "skill_id": clean_id,
        "project_slug": project_slug,
    })))
}

async fn override_project_skill(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((slug, skill_id)): Path<(String, String)>,
    Json(body): Json<ProjectSkillOverrideBody>,
) -> ApiResult<Json<ProjectSkillOverride>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let clean_slug = require_project(&state, &slug).await?;
    let clean_id = skill_id.trim().to_string();
    if clean_id.is_empty() || clean_id == HUB_GLOBAL_SKILL_SCOPE {
        return Err(ApiError::not_found(format!("skill '{clean_id}'")));
    }
    let effective = state
        .skill_engine
        .load_effective_skills(&clean_slug, false)
        .await?;
    let overridable = effective.skills.iter().any(|s| {
        s.id == clean_id && matches!(s.source, SkillSource::HubGlobal | SkillSource::Repo)
    });
    if !overridable {
        return Err(ApiError::not_found(format!(
            "Hub-global or repo skill '{clean_id}' for project '{clean_slug}'"
        )));
    }
    let saved = state
        .store
        .upsert_project_skill_override(UpsertProjectSkillOverride {
            project_slug: clean_slug.clone(),
            skill_id: clean_id,
            enabled: body.enabled,
            updated_by: Some(caller.agent_id),
        })
        .await?;
    state.skill_engine.on_skill_mutated(Some(&clean_slug));
    Ok(Json(saved))
}

async fn test_skill_triggers(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<SkillTriggerTestRequest>,
) -> ApiResult<Json<SkillTriggerTestResponse>> {
    let _caller = extract_caller(caller_ext)?;
    let clean_slug = require_project(&state, &slug).await?;
    let response = state.skill_engine.test_triggers(&clean_slug, body).await?;
    Ok(Json(response))
}

async fn reindex_project_skills(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<SkillReindexSummary>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let clean_slug = require_project(&state, &slug).await?;
    let summary = state
        .skill_engine
        .reindex_project_skills(&clean_slug)
        .await?;
    Ok(Json(summary))
}
