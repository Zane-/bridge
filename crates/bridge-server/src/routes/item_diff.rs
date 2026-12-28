//! `GET /api/items/{id}/diff`: bounded, secret-redacted PR diff pinned to the item's head.
//!
//! The diff comes from the hub's local checkout (`source: "local_git"`), or from the GitHub API
//! (`source: "github"`) when the checkout can't produce it.
//!
//! Status codes:
//! - `200` with [`ItemDiffResponse`].
//! - `400` when the item is not a PR or has no full 40-character `head_sha`.
//! - `404` when the item does not exist.
//! - `501` (`code: "diff_unavailable"`) when neither source can produce the diff. Clients fall
//!   back to opening the diff on GitHub.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bridge_core::{
    BridgeError, DiffLimits, DiffSource, ItemDiffResponse, ItemKind, ParsedDiff, Project, WorkItem,
    is_full_commit_sha,
};
use bridge_mcp::McpCaller;
use serde_json::json;

use crate::error::{ApiError, ApiResult};
use crate::item_diff::{DiffError, GithubDiff, compute_local_diff, parse_raw_diff};
use crate::routes::extract_caller;
use crate::state::AppState;

/// Cap on the whole GitHub fallback, kept under the app's request timeout.
const GITHUB_DIFF_TIMEOUT: Duration = Duration::from_secs(12);

fn unavailable(message: &str) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({ "error": message, "code": "diff_unavailable" })),
    )
        .into_response()
}

/// A diff from either source, before the item's current head is re-checked.
struct Computed {
    source: DiffSource,
    base_ref: String,
    base_sha: String,
    /// GitHub's head for the PR, when GitHub was asked.
    github_head: Option<String>,
    parsed: ParsedDiff,
}

/// Why the local checkout produced no diff.
enum LocalFailure {
    /// The request itself is invalid; GitHub isn't tried.
    Invalid(String),
    Unavailable(String),
}

async fn from_checkout(
    state: &AppState,
    project: &Project,
    head: &str,
) -> ApiResult<Result<Computed, LocalFailure>> {
    let repo = match state.hooks.project_repo_dir(&project.slug).await {
        Ok(repo) => repo,
        Err(BridgeError::Connector(msg) | BridgeError::InvalidInput(msg)) => {
            return Ok(Err(LocalFailure::Unavailable(msg)));
        }
        Err(err) => return Err(err.into()),
    };
    let base_ref = project.default_branch.trim().to_string();
    Ok(
        match compute_local_diff(&repo, &base_ref, head, DiffLimits::default()).await {
            Ok(local) => Ok(Computed {
                source: DiffSource::LocalGit,
                base_ref,
                base_sha: local.base_sha,
                github_head: None,
                parsed: local.parsed,
            }),
            Err(DiffError::Invalid(msg)) => Err(LocalFailure::Invalid(msg)),
            Err(DiffError::Unavailable(msg)) => Err(LocalFailure::Unavailable(msg)),
        },
    )
}

async fn from_github(
    state: &AppState,
    project: &Project,
    item: &WorkItem,
    head: &str,
) -> Result<Computed, String> {
    let pr_number = item
        .pr_number
        .ok_or_else(|| "the item has no PR number".to_string())?;
    let key = (
        project.slug.clone(),
        project.repo.clone().unwrap_or_default(),
        pr_number,
        head.to_string(),
    );
    let diff = if let Some(cached) = state.github_diffs.get(&key) {
        cached
    } else {
        let fetched = tokio::time::timeout(
            GITHUB_DIFF_TIMEOUT,
            state.hooks.github_pr_diff(&project.slug, pr_number, head),
        )
        .await
        .map_err(|_| "GitHub request timed out".to_string())?
        .map_err(|err| err.to_string())?;
        let diff = Arc::new(GithubDiff {
            base_ref: fetched.base_ref,
            base_sha: fetched.base_sha,
            github_head_sha: fetched.github_head_sha,
            parsed: parse_raw_diff(&fetched.diff, DiffLimits::default()),
        });
        state.github_diffs.insert(key, Arc::clone(&diff));
        diff
    };
    Ok(Computed {
        source: DiffSource::Github,
        base_ref: diff.base_ref.clone(),
        base_sha: diff.base_sha.clone(),
        github_head: Some(diff.github_head_sha.clone()),
        parsed: diff.parsed.clone(),
    })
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

    let computed = match from_checkout(&state, &project, &head).await? {
        Ok(computed) => computed,
        Err(LocalFailure::Invalid(msg)) => return Err(ApiError::bad_request(msg)),
        Err(LocalFailure::Unavailable(local)) => {
            match from_github(&state, &project, &item, &head).await {
                Ok(computed) => computed,
                Err(github) => {
                    return Ok(unavailable(&format!(
                        "local checkout: {local}; GitHub: {github}"
                    )));
                }
            }
        }
    };

    // The item's head may have moved while the diff was computed, and GitHub may already be
    // ahead of the item.
    let current_head = state
        .store
        .get_item(&item_id)
        .await?
        .and_then(|it| it.head_sha)
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty());
    let newer_head = current_head
        .filter(|h| *h != head)
        .or_else(|| computed.github_head.filter(|h| !h.is_empty() && *h != head));

    let parsed = computed.parsed;
    let body = ItemDiffResponse {
        item_id,
        pr_number: item.pr_number,
        base_ref: computed.base_ref,
        base_sha: Some(computed.base_sha),
        head_sha: head,
        source: computed.source,
        stale: newer_head.is_some(),
        current_head_sha: newer_head,
        truncated: parsed.truncated,
        total_files: parsed.total_files,
        total_additions: parsed.total_additions,
        total_deletions: parsed.total_deletions,
        files: parsed.files,
    };
    Ok(Json(body).into_response())
}
