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
    AgentRole, BridgeError, CreateExternalSkillRegistry, CreateProjectSkill, ExternalSkillRegistry,
    HUB_GLOBAL_SKILL_SCOPE, MemberRole, ProjectSkill, ProjectSkillEvalReport,
    ProjectSkillEvalRequest, ProjectSkillOverride, ProjectSkillsResponse, SkillRegistrySyncOutcome,
    SkillSource, SkillTriggerTestRequest, SkillTriggerTestResponse, UpdateExternalSkillRegistry,
    UpdateProjectSkill, UpsertProjectSkillOverride, is_local_file_repo_url,
    validate_registry_repo_url,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::skill_engine::{SkillEvalRunner, SkillReindexSummary};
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
            "/api/projects/{slug}/skills/eval",
            post(eval_project_skills),
        )
        .route(
            "/api/projects/{slug}/skills/reindex",
            post(reindex_project_skills),
        )
        .route(
            "/api/skills/registries/global",
            get(list_global_skill_registries).post(create_global_skill_registry),
        )
        .route(
            "/api/projects/{slug}/skills/registries",
            get(list_project_skill_registries).post(create_project_skill_registry),
        )
        .route(
            "/api/skills/registries/{id}",
            patch(update_skill_registry).delete(delete_skill_registry),
        )
        .route(
            "/api/skills/registries/{id}/sync",
            post(sync_skill_registry),
        )
}

/// Response for `GET /api/skills/global`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalSkillsResponse {
    /// Hub-global default skills.
    pub skills: Vec<ProjectSkill>,
}

/// Response for `GET /api/skills/registries/global` and
/// `GET /api/projects/{slug}/skills/registries`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSkillRegistriesResponse {
    /// Pinned external skill registries in scope.
    pub registries: Vec<ExternalSkillRegistry>,
}

const fn default_true() -> bool {
    true
}

/// Request body for creating a Hub-global or project-scoped external skill registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSkillRegistryBody {
    /// Human-readable registry name.
    pub name: String,
    /// Validated git repository URL.
    pub repo_url: String,
    /// Strict 40-character hexadecimal commit SHA.
    pub pinned_commit_sha: String,
    /// Optional safe relative subdirectory.
    #[serde(default)]
    pub subdir: Option<String>,
    /// Whether the registry starts enabled (defaults to `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
}

const fn is_hub_owner_admin(caller: &McpCaller) -> bool {
    matches!(caller.role, AgentRole::Admin) && caller.member.is_none() && caller.held_to.is_none()
}

fn require_hub_owner_admin(caller: &McpCaller) -> ApiResult<()> {
    if is_hub_owner_admin(caller) {
        Ok(())
    } else {
        Err(ApiError(BridgeError::Forbidden))
    }
}

fn enforce_registry_url_policy(state: &AppState, raw_url: &str) -> ApiResult<()> {
    let validated = validate_registry_repo_url(raw_url)?;
    if !state.skill_engine.allow_local_file_registry_urls() && is_local_file_repo_url(&validated) {
        return Err(ApiError::bad_request(
            "local file:// external skill registry URLs are disabled by Hub security policy",
        ));
    }
    Ok(())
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
        s.id == clean_id
            && matches!(
                s.source,
                SkillSource::HubGlobal | SkillSource::Repo | SkillSource::ExternalRegistry
            )
    });
    if !overridable {
        return Err(ApiError::not_found(format!(
            "Hub-global, repo, or external registry skill '{clean_id}' for project '{clean_slug}'"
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

async fn eval_project_skills(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<ProjectSkillEvalRequest>,
) -> ApiResult<Json<ProjectSkillEvalReport>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = require_project(&state, &slug).await?;
    if !caller.reach(MemberRole::Viewer).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let runner = SkillEvalRunner::new(std::sync::Arc::clone(&state.skill_engine));
    let report = runner.evaluate_project_skills(&clean_slug, &body).await?;
    Ok(Json(report))
}

async fn list_global_skill_registries(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<ExternalSkillRegistriesResponse>> {
    let _caller = extract_caller(caller_ext)?;
    let registries = state.store.list_skill_registries(None, true).await?;
    Ok(Json(ExternalSkillRegistriesResponse { registries }))
}

async fn create_global_skill_registry(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<CreateSkillRegistryBody>,
) -> ApiResult<(StatusCode, Json<ExternalSkillRegistry>)> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    enforce_registry_url_policy(&state, &body.repo_url)?;
    let created = state
        .store
        .create_skill_registry(CreateExternalSkillRegistry {
            project_slug: None,
            name: body.name,
            repo_url: body.repo_url,
            pinned_commit_sha: body.pinned_commit_sha,
            subdir: body.subdir,
            enabled: body.enabled,
            created_by: Some(caller.agent_id),
        })
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn list_project_skill_registries(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<ExternalSkillRegistriesResponse>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = require_project(&state, &slug).await?;
    if !caller.reach(MemberRole::Viewer).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let registries = state
        .store
        .list_skill_registries(Some(&clean_slug), true)
        .await?;
    Ok(Json(ExternalSkillRegistriesResponse { registries }))
}

async fn create_project_skill_registry(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<CreateSkillRegistryBody>,
) -> ApiResult<(StatusCode, Json<ExternalSkillRegistry>)> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    let clean_slug = require_project(&state, &slug).await?;
    enforce_registry_url_policy(&state, &body.repo_url)?;
    let created = state
        .store
        .create_skill_registry(CreateExternalSkillRegistry {
            project_slug: Some(clean_slug),
            name: body.name,
            repo_url: body.repo_url,
            pinned_commit_sha: body.pinned_commit_sha,
            subdir: body.subdir,
            enabled: body.enabled,
            created_by: Some(caller.agent_id),
        })
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_skill_registry(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateExternalSkillRegistry>,
) -> ApiResult<Json<ExternalSkillRegistry>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    let clean_id = id.trim();
    let before = state
        .store
        .get_skill_registry(clean_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("skill registry '{clean_id}'")))?;
    if let Some(ref repo_url) = body.repo_url {
        enforce_registry_url_policy(&state, repo_url)?;
    }
    let updated = state.store.update_skill_registry(clean_id, body).await?;
    let changed = before.repo_url != updated.repo_url
        || before.pinned_commit_sha != updated.pinned_commit_sha
        || before.subdir != updated.subdir
        || before.enabled != updated.enabled;
    if changed {
        state.skill_engine.invalidate_registry_cache(&before).await;
        state.skill_engine.invalidate_registry_cache(&updated).await;
        let scope = (!updated.is_global)
            .then_some(updated.project_slug.as_deref())
            .flatten();
        state.skill_engine.on_skill_mutated(scope);
    }
    Ok(Json(updated))
}

async fn delete_skill_registry(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    let clean_id = id.trim();
    let existing = state
        .store
        .get_skill_registry(clean_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("skill registry '{clean_id}'")))?;
    let deleted = state.store.delete_skill_registry(clean_id).await?;
    if !deleted {
        return Err(ApiError::not_found(format!("skill registry '{clean_id}'")));
    }
    state
        .skill_engine
        .invalidate_registry_cache(&existing)
        .await;
    state
        .skill_engine
        .remove_registry_mirror(&existing.id)
        .await;
    let scope = (!existing.is_global)
        .then_some(existing.project_slug.as_deref())
        .flatten();
    state.skill_engine.on_skill_mutated(scope);
    Ok(Json(json!({ "deleted": true })))
}

async fn sync_skill_registry(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<SkillRegistrySyncOutcome>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    let outcome = state.skill_engine.sync_registry(id.trim()).await?;
    Ok(Json(outcome))
}
