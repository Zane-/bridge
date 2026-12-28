//! REST handler for scalable cross-channel and cross-thread chat search (`GET /api/search`).

use axum::Json;
use axum::extract::{Extension, Query, State};
use bridge_core::{
    ChatSearchHit, ChatSearchQuery, DEFAULT_SEARCH_LIMIT, MAX_SEARCH_LIMIT, MemberRole, SearchScope,
};
use bridge_mcp::{McpCaller, reach};
use serde::{Deserialize, Serialize};

use crate::error::ApiResult;
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

/// Query parameters for `GET /api/search`.
#[derive(Debug, Default, Deserialize)]
pub struct SearchQueryParams {
    /// Optional project slug (`?project=bridge`).
    #[serde(default)]
    pub project: Option<String>,
    /// Raw search query (`?q=...`).
    #[serde(default)]
    pub q: Option<String>,
    /// Search scope (`all`, `channels`, or `threads`).
    #[serde(default)]
    pub scope: Option<SearchScope>,
    /// Maximum hits to return (clamped to `1..=50`).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// JSON envelope returned by `GET /api/search`.
#[derive(Debug, Clone, Serialize)]
pub struct SearchResponse {
    /// Echoed trimmed search query.
    pub query: String,
    /// Active search scope.
    pub scope: SearchScope,
    /// Ranked matches across channels, forum threads, and thread replies.
    pub hits: Vec<ChatSearchHit>,
}

/// `GET /api/search?project=<slug>&q=<query>&scope=<all|channels|threads>&limit=<n>`
pub async fn search_chat(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(params): Query<SearchQueryParams>,
) -> ApiResult<Json<SearchResponse>> {
    let caller = extract_caller(caller_ext)?;
    let query_text = clean_opt(params.q).unwrap_or_default();
    let scope = params.scope.unwrap_or_default();
    let limit = params
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);

    if query_text.is_empty() {
        return Ok(Json(SearchResponse {
            query: String::new(),
            scope,
            hits: Vec::new(),
        }));
    }

    let search = ChatSearchQuery {
        project_slug: clean_opt(params.project),
        query: query_text.clone(),
        scope,
        limit,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let hits = reach::search_chat(state.store.as_ref(), &reach, search).await?;

    Ok(Json(SearchResponse {
        query: query_text,
        scope,
        hits,
    }))
}
