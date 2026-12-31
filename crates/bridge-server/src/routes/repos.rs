//! Admin-only "create a GitHub repository + Bridge project" flow for Settings → Projects.

use std::path::PathBuf;

use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use bridge_core::{
    BridgeError, CreateGitHubRepo, GITIGNORE_TEMPLATES, GitHubRepoInfo, LICENSES, Project,
    RepoVisibility, UpsertProject, is_valid_project_slug, slug_from_repo_name,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{info, warn};

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::routes::dispatch_config::{DispatchEnrollOutcome, enroll_new_project_in_dispatch};
use crate::routes::extract_caller;
use crate::state::AppState;

/// Routes for creating a GitHub repository + Bridge project.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/github-repo",
            post(create_github_repo_project),
        )
        .route(
            "/api/projects/github-repo/options",
            get(github_repo_options),
        )
}

/// `GET /api/projects/github-repo/options`
pub async fn github_repo_options(
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<Value>> {
    let _caller = extract_caller(caller_ext)?;
    let licenses: Vec<Value> = LICENSES
        .iter()
        .map(|(key, name)| json!({ "key": key, "name": name }))
        .collect();
    Ok(Json(json!({
        "gitignore_templates": GITIGNORE_TEMPLATES,
        "licenses": licenses,
    })))
}

/// Body for `POST /api/projects/github-repo`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateGitHubRepoProjectRequest {
    pub owner: String,
    pub name: String,
    #[serde(default)]
    pub visibility: RepoVisibility,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub add_readme: bool,
    #[serde(default)]
    pub gitignore: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    /// Clone into `~/Projects/<slug>` after creating.
    #[serde(default)]
    pub clone: bool,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
}

/// Response for `POST /api/projects/github-repo`.
#[derive(Debug, Serialize)]
pub struct CreateGitHubRepoProjectResponse {
    pub project: Project,
    pub repo: GitHubRepoInfo,
    /// Local checkout path when `clone` succeeded.
    pub local_path: Option<String>,
    /// Why the optional clone failed (the repo and project were still created).
    pub clone_error: Option<String>,
    /// Whether the project was automatically enrolled in `dispatch.toml` and hot-reloaded.
    #[serde(default)]
    pub dispatch_enrolled: bool,
    /// Why optional dispatch enrollment failed (the repo and project were still created).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatch_error: Option<String>,
}

fn projects_root() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| PathBuf::from(home).join("Projects"))
}

fn is_valid_branch(branch: &str) -> bool {
    (1..=100).contains(&branch.len())
        && branch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
        && !branch.starts_with(['-', '/', '.'])
        && !branch.contains("..")
}

/// Validated, side-effect-free plan for one create request.
struct CreatePlan {
    spec: CreateGitHubRepo,
    slug: String,
    default_branch: String,
    clone_dest: Option<PathBuf>,
}

/// Checks every precondition (input validation, slug and clone-path availability) so nothing
/// is created on GitHub unless the whole request can succeed.
async fn plan_create(
    state: &AppState,
    body: &CreateGitHubRepoProjectRequest,
) -> ApiResult<CreatePlan> {
    let spec = CreateGitHubRepo {
        owner: body.owner.clone(),
        name: body.name.clone(),
        visibility: body.visibility,
        description: body.description.clone(),
        add_readme: body.add_readme,
        gitignore: body.gitignore.clone(),
        license: body.license.clone(),
    }
    .normalized()?;

    let slug = body
        .slug
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| slug_from_repo_name(&spec.name));
    if !is_valid_project_slug(&slug) {
        return Err(ApiError(BridgeError::InvalidInput(
            "slug must be 1-64 of lowercase letters, digits or '-'".to_string(),
        )));
    }
    let default_branch = body
        .default_branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .unwrap_or("main")
        .to_string();
    if !is_valid_branch(&default_branch) {
        return Err(ApiError(BridgeError::InvalidInput(
            "default_branch is not a valid branch name".to_string(),
        )));
    }
    if state.store.get_project(&slug).await?.is_some() {
        return Err(ApiError(BridgeError::Conflict(format!(
            "a Bridge project with slug '{slug}' already exists"
        ))));
    }
    let clone_dest = if body.clone {
        let root = projects_root().ok_or_else(|| {
            BridgeError::InvalidInput("cannot clone: HOME is not set on the server".to_string())
        })?;
        let dest = root.join(&slug);
        if dest.exists() {
            return Err(ApiError(BridgeError::Conflict(format!(
                "{} already exists; pick another slug or turn off clone",
                dest.display()
            ))));
        }
        Some(dest)
    } else {
        None
    };
    Ok(CreatePlan {
        spec,
        slug,
        default_branch,
        clone_dest,
    })
}

/// Creates the projects root (e.g. `~/Projects` on a fresh host) and clones into `dest`.
async fn clone_into(
    state: &AppState,
    full_name: &str,
    dest: &std::path::Path,
) -> Result<(), BridgeError> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|err| {
            BridgeError::Connector(format!("could not create {}: {err}", parent.display()))
        })?;
    }
    state.hooks.clone_github_repo(full_name, dest).await
}

/// `POST /api/projects/github-repo` (admin only): creates the GitHub repository, optionally
/// clones it into `~/Projects/<slug>`, then registers the Bridge project pointing at it.
pub async fn create_github_repo_project(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<CreateGitHubRepoProjectRequest>,
) -> ApiResult<(StatusCode, Json<CreateGitHubRepoProjectResponse>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let CreatePlan {
        spec,
        slug,
        default_branch,
        clone_dest,
    } = plan_create(&state, &body).await?;

    let repo = state.hooks.create_github_repo(spec.clone()).await?;
    info!(repo = %repo.full_name, actor = %caller.agent_id, "created GitHub repository");

    let (local_path, clone_error) = match clone_dest {
        None => (None, None),
        Some(dest) => match clone_into(&state, &repo.full_name, &dest).await {
            Ok(()) => (Some(dest.display().to_string()), None),
            Err(err) => {
                warn!(repo = %repo.full_name, error = %err, "clone after repo create failed");
                (None, Some(err.to_string()))
            }
        },
    };

    let mut codepaths = Vec::new();
    if let Some(path) = &local_path {
        codepaths.push(path.clone());
    }
    codepaths.push(repo.url.clone());
    let project_name = body
        .project_name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| spec.name.clone());
    let goal = body
        .goal
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty())
        .or_else(|| spec.description.clone());
    let project = state
        .store
        .upsert_project(UpsertProject {
            slug,
            name: project_name,
            repo: Some(repo.full_name.clone()),
            default_branch: Some(default_branch),
            goal,
            codepaths: Some(codepaths),
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;

    let (dispatch_enrolled, dispatch_error) = match local_path.as_deref() {
        Some(cwd) => {
            match enroll_new_project_in_dispatch(&state, &project.slug, std::path::Path::new(cwd))
                .await
            {
                Ok(DispatchEnrollOutcome::Enrolled | DispatchEnrollOutcome::AlreadyConfigured) => {
                    (true, None)
                }
                Ok(DispatchEnrollOutcome::Skipped) => (false, None),
                Err(err) => {
                    warn!(
                        slug = %project.slug,
                        error = %err,
                        "auto-enrolling new GitHub project in dispatch.toml failed"
                    );
                    (false, Some(err))
                }
            }
        }
        None => (false, None),
    };

    Ok((
        StatusCode::CREATED,
        Json(CreateGitHubRepoProjectResponse {
            project,
            repo,
            local_path,
            clone_error,
            dispatch_enrolled,
            dispatch_error,
        }),
    ))
}
