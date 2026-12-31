//! `GET /api/projects/{slug}/files` — the files shared in a project, thread, item or channel.
//!
//! Returns metadata and references only; bytes stay behind `GET /api/attachments/{id}`.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::routing::get;
use bridge_core::{FileKind, ProjectFilesQuery, ProjectFilesResponse};
use bridge_mcp::McpCaller;
use serde::Deserialize;

use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/projects/{slug}/files", get(list_project_files))
}

#[derive(Debug, Deserialize)]
struct FilesParams {
    channel: Option<String>,
    q: Option<String>,
    kind: Option<FileKind>,
    limit: Option<usize>,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    archived: bool,
}

async fn list_project_files(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Query(params): Query<FilesParams>,
) -> ApiResult<Json<ProjectFilesResponse>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = slug.trim().to_ascii_lowercase();
    let project = state
        .store
        .get_project(&clean_slug)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("project '{clean_slug}'")))?;
    let include_private_activity = caller.can_see_private_activity(&project.slug);

    let files = state
        .store
        .list_project_files(ProjectFilesQuery {
            project_slug: project.slug,
            channel: params.channel,
            q: params.q,
            kind: params.kind,
            limit: params.limit,
            offset: params.offset,
            // Files are always strictly project-scoped; never bleed attachments from other projects.
            same_project_only: true,
            archived: params.archived,
            include_private_activity,
        })
        .await?;
    Ok(Json(files))
}
