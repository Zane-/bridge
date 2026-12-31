//! REST handlers for the "What's New" release slideshow manifest and per-person seen markers.

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use bridge_core::{ApprovalFilter, ApprovalState, BridgeError, MemberRole, ReleaseSeen};
use bridge_mcp::{McpCaller, reach};
use serde::Serialize;

use crate::error::{ApiError, ApiResult};
use crate::releases::{ReleaseNote, is_known_release_version, release_manifest};
use crate::routes::workspace::ProjectQuery;
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

/// Response payload for `GET /api/releases`.
#[derive(Debug, Serialize)]
pub struct ReleasesResponse {
    /// Current latest release version.
    pub latest_version: String,
    /// Most recent release version already marked seen by the authenticated person, if any.
    pub last_seen_version: Option<String>,
    /// All release versions marked seen by the authenticated person.
    pub seen_versions: Vec<String>,
    /// Count of pending, unexpired approvals the caller can see (used by the approval-first guard).
    pub pending_approvals_total: usize,
    /// Ordered release entries (newest first).
    pub releases: Vec<ReleaseNote>,
}

/// Response payload for `POST /api/releases/{version}/seen`.
#[derive(Debug, Serialize)]
pub struct MarkReleaseSeenResponse {
    /// Persisted seen record for this user + version.
    pub seen: ReleaseSeen,
    /// Current latest release version.
    pub latest_version: String,
    /// Most recent release version marked seen by the authenticated person.
    pub last_seen_version: Option<String>,
    /// All release versions marked seen by the authenticated person.
    pub seen_versions: Vec<String>,
}

/// `GET /api/releases[?project=<slug>]`
pub async fn get_releases(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ProjectQuery>,
) -> ApiResult<Json<ReleasesResponse>> {
    let caller = extract_caller(caller_ext)?;
    let manifest = release_manifest()?;
    let seen = state.store.list_seen_releases(&caller.agent_id).await?;
    let reach = caller.reach(MemberRole::Viewer);
    let pending_approvals_total = if let Some(slug) = clean_opt(query.project) {
        reach::list_approvals(
            state.store.as_ref(),
            &reach,
            ApprovalFilter {
                project_slug: Some(slug),
                channel: None,
                state: Some(ApprovalState::Pending),
                limit: Some(200),
            },
        )
        .await?
        .len()
    } else {
        reach::count_pending_approvals(state.store.as_ref(), &reach).await?
    };
    let last_seen_version = seen.last().map(|r| r.version.clone());
    let seen_versions = seen.into_iter().map(|r| r.version).collect();
    Ok(Json(ReleasesResponse {
        latest_version: manifest.latest_version.clone(),
        last_seen_version,
        seen_versions,
        pending_approvals_total,
        releases: manifest.releases.clone(),
    }))
}

/// `POST /api/releases/{version}/seen`
pub async fn mark_release_seen(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(version): Path<String>,
) -> ApiResult<Json<MarkReleaseSeenResponse>> {
    let caller = extract_caller(caller_ext)?;
    let trimmed = version.trim();
    if !is_known_release_version(trimmed)? {
        return Err(ApiError(BridgeError::NotFound(format!(
            "release version '{trimmed}' not found"
        ))));
    }
    let seen = state
        .store
        .mark_release_seen(&caller.agent_id, trimmed)
        .await?;
    let all_seen = state.store.list_seen_releases(&caller.agent_id).await?;
    let last_seen_version = all_seen.last().map(|r| r.version.clone());
    let seen_versions = all_seen.into_iter().map(|r| r.version).collect();
    let manifest = release_manifest()?;
    Ok(Json(MarkReleaseSeenResponse {
        seen,
        latest_version: manifest.latest_version.clone(),
        last_seen_version,
        seen_versions,
    }))
}
