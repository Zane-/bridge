//! REST handlers for Project Skills (`0d9b23ef`).
//!
//! - `GET /api/projects/{slug}/skills` — list combined trusted skills (admin DB skills +
//!   default-branch `.bridge/skills/**/SKILL.md`) for any authenticated caller.
//! - `POST /api/projects/{slug}/skills` — create an admin-managed skill (admin only).
//! - `PATCH /api/skills/{id}` — update an admin-managed skill (admin only).
//! - `DELETE /api/skills/{id}` — delete an admin-managed skill (admin only).

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch};
use bridge_core::{
    BridgeError, CreateProjectSkill, ProjectSkill, ProjectSkillsResponse, UpdateProjectSkill,
};
use bridge_mcp::McpCaller;
use serde_json::{Value, json};

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::skills::load_trusted_repo_skills;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{slug}/skills",
            get(list_project_skills).post(create_project_skill),
        )
        .route(
            "/api/skills/{id}",
            patch(update_project_skill).delete(delete_project_skill),
        )
}

async fn list_project_skills(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<ProjectSkillsResponse>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = slug.trim().to_ascii_lowercase();
    let project = state
        .store
        .get_project(&clean_slug)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("project '{clean_slug}'")))?;

    let admin_skills = state.store.list_project_skills(Some(&clean_slug)).await?;
    let default_branch = project.default_branch.trim().to_string();

    let repo_outcome = match state.hooks.project_repo_dir(&project.slug).await {
        Ok(repo_dir) => {
            // Refreshing runs `git fetch` with the hub owner's credentials.
            let refresh = caller.member.is_none() && caller.held_to.is_none();
            load_trusted_repo_skills(&repo_dir, &clean_slug, &default_branch, refresh).await
        }
        Err(BridgeError::Connector(msg) | BridgeError::InvalidInput(msg)) => {
            crate::skills::RepoSkillsOutcome {
                error: Some(msg),
                ..crate::skills::RepoSkillsOutcome::default()
            }
        }
        Err(err) => return Err(err.into()),
    };

    let mut combined = admin_skills;
    combined.extend(repo_outcome.skills);

    Ok(Json(ProjectSkillsResponse {
        project_slug: clean_slug,
        default_branch,
        repo_ref: repo_outcome.repo_ref,
        repo_commit_sha: repo_outcome.repo_commit_sha,
        repo_error: repo_outcome.error,
        warnings: repo_outcome.warnings,
        skills: combined,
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
    let clean_slug = slug.trim().to_ascii_lowercase();
    if state.store.get_project(&clean_slug).await?.is_none() {
        return Err(ApiError::not_found(format!("project '{clean_slug}'")));
    }
    body.project_slug = clean_slug;
    body.created_by = caller.agent_id;
    let created = state.store.create_project_skill(body).await?;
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
    Ok(Json(json!({
        "deleted": true,
        "skill_id": clean_id,
        "project_slug": project_slug,
    })))
}
