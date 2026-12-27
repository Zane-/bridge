//! `GET /api/items/{id}/diff`: bounded, secret-redacted PR diff pinned to the item's head.
//!
//! Status codes:
//! - `200` with [`ItemDiffResponse`] (`source: "local_git"`).
//! - `400` when the item is not a PR or has no full 40-character `head_sha`.
//! - `404` when the item does not exist.
//! - `501` (`code: "diff_unavailable"`) when this hub can't compute the diff locally (no local
//!   checkout configured, commit missing after fetch, no merge-base). Clients fall back to
//!   opening the diff on GitHub.

use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bridge_core::{
    BridgeError, DiffLimits, DiffSource, ItemDiffResponse, ItemKind, is_full_commit_sha,
};
use bridge_mcp::McpCaller;
use serde_json::json;

use crate::error::{ApiError, ApiResult};
use crate::item_diff::{DiffError, compute_local_diff};
use crate::routes::extract_caller;
use crate::state::AppState;

fn unavailable(message: &str) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({ "error": message, "code": "diff_unavailable" })),
    )
        .into_response()
}

/// `GET /api/items/{id}/diff`
pub async fn get_item_diff(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let _caller = extract_caller(caller_ext)?;
    let item_id = id.trim().to_string();
    let item = state
        .store
        .get_item(&item_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("work item '{item_id}'")))?;
    if item.kind != ItemKind::Pr {
        return Err(ApiError::bad_request(format!(
            "work item '{item_id}' is not a PR"
        )));
    }
    let head = item
        .head_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| is_full_commit_sha(s))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| {
            ApiError::bad_request(format!(
                "work item '{item_id}' has no full 40-character head_sha"
            ))
        })?;
    let project = state
        .store
        .get_project(&item.project_slug)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("project '{}'", item.project_slug)))?;
    let base_ref = project.default_branch.trim().to_string();

    let repo = match state.hooks.project_repo_dir(&project.slug).await {
        Ok(repo) => repo,
        Err(BridgeError::Connector(msg) | BridgeError::InvalidInput(msg)) => {
            return Ok(unavailable(&msg));
        }
        Err(err) => return Err(err.into()),
    };

    let local = match compute_local_diff(&repo, &base_ref, &head, DiffLimits::default()).await {
        Ok(local) => local,
        Err(DiffError::Invalid(msg)) => return Err(ApiError::bad_request(msg)),
        Err(DiffError::Unavailable(msg)) => return Ok(unavailable(&msg)),
    };

    // The item's head may have moved while git was running.
    let current_head = state
        .store
        .get_item(&item_id)
        .await?
        .and_then(|it| it.head_sha)
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty());
    let head_moved = current_head.as_deref().is_some_and(|h| h != head);

    let parsed = local.parsed;
    let body = ItemDiffResponse {
        item_id,
        pr_number: item.pr_number,
        base_ref,
        base_sha: Some(local.base_sha),
        head_sha: head,
        source: DiffSource::LocalGit,
        stale: head_moved,
        current_head_sha: if head_moved { current_head } else { None },
        truncated: parsed.truncated,
        total_files: parsed.total_files,
        total_additions: parsed.total_additions,
        total_deletions: parsed.total_deletions,
        files: parsed.files,
    };
    Ok(Json(body).into_response())
}
